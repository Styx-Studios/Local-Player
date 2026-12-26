//! The end of the user's session (`WM_QUERYENDSESSION`, `WM_ENDSESSION`) reaches the app before
//! Windows gets its answer.
//!
//! No session is ended here: a second thread of the test sends the two messages with
//! `SendMessageW` to the one hidden window the test itself created, and to nothing else. Each
//! scenario has its own process because the event loop is global and must own the main thread; the
//! window is never shown nor activated.

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
mod windows {
    use std::io::Read;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        PeekMessageW, SendMessageW, ENDSESSION_CRITICAL, ENDSESSION_LOGOFF, MSG, PM_NOREMOVE,
        WM_ENDSESSION, WM_QUERYENDSESSION,
    };
    use winit::application::ApplicationHandler;
    use winit::event::{SessionEndPhase, SessionEnding, WindowEvent};
    use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
    use winit::platform::windows::WindowAttributesExtWindows;
    use winit::window::{Window, WindowId};

    const LOG_OFF: LPARAM = ENDSESSION_LOGOFF as LPARAM;
    const FORCED_LOG_OFF: LPARAM = (ENDSESSION_LOGOFF | ENDSESSION_CRITICAL) as LPARAM;

    /// A session that is called off, then one that ends.
    const MESSAGES: [(u32, WPARAM, LPARAM); 4] = [
        (WM_QUERYENDSESSION, 0, 0),
        (WM_ENDSESSION, 0, 0),
        (WM_QUERYENDSESSION, 0, LOG_OFF),
        (WM_ENDSESSION, 1, FORCED_LOG_OFF),
    ];

    fn expected_events() -> Vec<SessionEnding> {
        let event = |phase, critical, log_off| {
            let mut event = SessionEnding::new(phase);
            event.critical = critical;
            event.log_off = log_off;
            event
        };
        vec![
            event(SessionEndPhase::Query, false, false),
            event(SessionEndPhase::Cancelled, false, false),
            event(SessionEndPhase::Query, false, true),
            event(SessionEndPhase::Ending, true, true),
        ]
    }

    /// What the sender saw when one `SendMessageW` returned.
    #[derive(Debug, PartialEq, Eq)]
    struct Sent {
        answer: LRESULT,
        /// Events the app had finished handling by then.
        handled: usize,
    }

    #[derive(Debug)]
    enum UserEvent {
        SendWhileBusy,
        Sent(Vec<Sent>),
    }

    struct App {
        scenario: String,
        window: Option<Window>,
        proxy: EventLoopProxy<UserEvent>,
        handled: Arc<Mutex<Vec<SessionEnding>>>,
        sent: Option<Vec<Sent>>,
    }

    impl App {
        /// Sends [`MESSAGES`] to our own window from another thread, one after the other. The
        /// returned flag is set when the last one was answered.
        fn send_from_another_thread(&self) -> Arc<AtomicBool> {
            let window = self.window.as_ref().expect("window");
            assert_eq!(window.is_visible(), Some(false), "the test window must stay hidden");
            let hwnd = u64::from(window.id()) as HWND;
            assert_ne!(hwnd, 0);
            let handled = Arc::clone(&self.handled);
            let proxy = self.proxy.clone();
            let done = Arc::new(AtomicBool::new(false));
            let finished = Arc::clone(&done);
            thread::spawn(move || {
                let sent = MESSAGES
                    .iter()
                    .map(|&(msg, wparam, lparam)| {
                        // SAFETY: `hwnd` is the hidden window of this process, alive until the
                        // app gets `UserEvent::Sent`, sent below. The messages carry no pointers.
                        let answer = unsafe { SendMessageW(hwnd, msg, wparam, lparam) };
                        Sent { answer, handled: handled.lock().expect("events").len() }
                    })
                    .collect();
                finished.store(true, Ordering::Release);
                proxy.send_event(UserEvent::Sent(sent)).expect("event loop");
            });
            done
        }
    }

    impl ApplicationHandler<UserEvent> for App {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            let mut attributes = Window::default_attributes()
                .with_title("winit session end test")
                .with_visible(false)
                .with_active(false)
                .with_skip_taskbar(true)
                .with_drag_and_drop(false);
            if self.scenario != "default" {
                attributes = attributes.with_session_end_events(true);
            }
            self.window = Some(event_loop.create_window(attributes).expect("window"));
            if self.scenario == "busy-handler" {
                self.proxy.send_event(UserEvent::SendWhileBusy).expect("event loop");
            } else {
                self.send_from_another_thread();
            }
        }

        fn window_event(&mut self, _: &ActiveEventLoop, window_id: WindowId, event: WindowEvent) {
            if let WindowEvent::SessionEnding(ending) = event {
                let window = self.window.as_ref().expect("window");
                assert_eq!(window_id, window.id());
                // What an app reads to save the geometry of its window. All of it takes the
                // window's lock, which must not be held while the app handles the event.
                assert_eq!(window.fullscreen(), None);
                assert!(!window.is_maximized());
                assert!(window.scale_factor() > 0.0);
                // The app takes its time to save: an answer that did not wait would show.
                thread::sleep(Duration::from_millis(100));
                self.handled.lock().expect("events").push(ending);
            }
        }

        fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
            match event {
                UserEvent::SendWhileBusy => {
                    // What a blocking native dialog does inside the handler: its own message loop.
                    let hwnd = u64::from(self.window.as_ref().expect("window").id()) as HWND;
                    let done = self.send_from_another_thread();
                    let deadline = Instant::now() + Duration::from_secs(5);
                    while !done.load(Ordering::Acquire) {
                        assert!(Instant::now() < deadline, "the messages were not answered");
                        // SAFETY: `MSG` is plain data, for which zero is valid, and the pointer
                        // is to a live local. Sent messages are dispatched by the call itself;
                        // posted ones are left in the queue.
                        unsafe {
                            let mut msg: MSG = std::mem::zeroed();
                            PeekMessageW(&mut msg, hwnd, 0, 0, PM_NOREMOVE);
                        }
                        thread::sleep(Duration::from_millis(1));
                    }
                    assert!(
                        self.handled.lock().expect("events").is_empty(),
                        "the busy handler was re-entered"
                    );
                },
                UserEvent::Sent(sent) => {
                    self.sent = Some(sent);
                    event_loop.exit();
                },
            }
        }
    }

    fn child(scenario: String) {
        // Should the parent die before it can stop this process.
        thread::spawn(|| {
            thread::sleep(Duration::from_secs(20));
            std::process::abort();
        });
        tracing_subscriber::fmt().with_writer(std::io::stderr).with_ansi(false).init();

        let event_loop = EventLoop::<UserEvent>::with_user_event().build().expect("event loop");
        let mut app = App {
            scenario: scenario.clone(),
            window: None,
            proxy: event_loop.create_proxy(),
            handled: Arc::default(),
            sent: None,
        };
        event_loop.run_app(&mut app).expect("run app");

        // 1 (`TRUE`): the session may end. That is also what `DefWindowProcW` answers.
        let answers = [1, 0, 1, 0];
        // How many events the app had handled when each message was answered, and in all.
        let (handled_at_answer, events) = match scenario.as_str() {
            "opted-in" => ([1, 2, 3, 4], expected_events()),
            "busy-handler" => ([0, 0, 0, 0], expected_events()),
            "default" => ([0, 0, 0, 0], Vec::new()),
            _ => panic!("unknown scenario {scenario}"),
        };
        let expected: Vec<_> = answers
            .into_iter()
            .zip(handled_at_answer)
            .map(|(answer, handled)| Sent { answer, handled })
            .collect();
        assert_eq!(app.sent, Some(expected));
        assert_eq!(*app.handled.lock().expect("events"), events);
        println!("scenario passed: {scenario}");
    }

    /// Stops the scenario's process on every way out, a failed assertion included.
    struct Running(Child);

    impl Drop for Running {
        fn drop(&mut self) {
            // Both fail only for a process that already ended.
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    pub fn run() {
        if let Some(scenario) = std::env::args().nth(1).filter(|s| !s.starts_with('-')) {
            child(scenario);
            return;
        }
        for scenario in ["opted-in", "default", "busy-handler"] {
            let mut running = Running(
                Command::new(std::env::current_exe().expect("test executable"))
                    .arg(scenario)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .expect("start scenario"),
            );
            let deadline = Instant::now() + Duration::from_secs(15);
            let status = loop {
                if let Some(status) = running.0.try_wait().expect("wait for scenario") {
                    break status;
                }
                assert!(Instant::now() < deadline, "scenario {scenario} did not end in time");
                thread::sleep(Duration::from_millis(50));
            };
            let mut stdout = String::new();
            let mut stderr = String::new();
            let child = &mut running.0;
            let out = child.stdout.as_mut().expect("scenario stdout");
            out.read_to_string(&mut stdout).expect("read stdout");
            let err = child.stderr.as_mut().expect("scenario stderr");
            err.read_to_string(&mut stderr).expect("read stderr");
            assert!(status.success(), "scenario {scenario}: {status}\n{stdout}\n{stderr}");
            assert!(
                stdout.contains(&format!("scenario passed: {scenario}")),
                "scenario {scenario} exited before completion:\n{stdout}\n{stderr}"
            );
            assert_eq!(
                stderr.matches("arrived while the event handler was busy").count(),
                if scenario == "busy-handler" { MESSAGES.len() } else { 0 },
                "scenario {scenario}: late events, and only those, are logged:\n{stderr}"
            );
            println!("test windows_session_end::{scenario} ... ok");
        }
    }
}

#[cfg(windows)]
fn main() {
    windows::run();
}
