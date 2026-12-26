//! When the message box appears and what it says. None appears here.

use super::{
    launch::{Attempt, Failure},
    launch_tests::{LINUX_BUILD, MAC_BUILD, WINDOWS_BUILD},
    notice::{FailureText, Place, body, filled, names, place, tell},
    *,
};
use std::{cell::RefCell, path::Path};

fn failure(attempts: &[(Backends, &str)], chosen_by_user: bool) -> Failure {
    let attempts = attempts.iter().map(|(backends, error)| Attempt { backends: *backends, error: (*error).into() }).collect();
    Failure { attempts, chosen_by_user }
}

#[test]
fn the_box_appears_only_on_windows_where_stderr_tells_nobody() {
    for windows in [true, false] {
        for lost in [true, false] {
            for automated in [true, false] {
                let expected = if windows && lost && !automated { Place::MessageBox } else { Place::Stderr };
                assert_eq!(place(windows, lost, automated), expected, "windows {windows}, stderr lost {lost}, automated {automated}");
            }
        }
    }
}

#[test]
fn the_message_goes_to_one_place_only() {
    for (at, in_box) in [(Place::MessageBox, true), (Place::Stderr, false)] {
        let (boxes, mut stderr) = (RefCell::new(Vec::new()), Vec::new());
        tell(at, "The title", "The body", |title, body| boxes.borrow_mut().push((title.to_owned(), body.to_owned())), &mut stderr);
        let written = String::from_utf8(stderr).expect("text");
        if in_box {
            assert_eq!(*boxes.borrow(), [("The title".to_owned(), "The body".to_owned())]);
            assert_eq!(written, "");
        } else {
            assert!(boxes.borrow().is_empty());
            assert_eq!(written, "The title\n\nThe body\n");
        }
    }
}

#[test]
fn the_message_says_what_failed_what_was_tried_and_the_way_out() {
    let failed = failure(&[(Backends::DX12, "no device"), (Backends::GL, "no adapter")], false);
    let record = Path::new("C:/Users/x/AppData/Roaming/app/graphics.log");
    let message = body(&FailureText::default(), "Local App", WINDOWS_BUILD, &failed, Some(record));
    let expected = "\
Local App did not open: none of the graphics drivers of this computer could draw its window.

What was tried:
- DirectX 12: no device
- OpenGL: no adapter

Updating the video driver, from the maker of the graphics card or through Windows Update, usually solves this.

";
    let expected = format!("{expected}The details are in this file:\n{}", record.display());
    assert_eq!(message, expected, "both were tried: nothing to choose by hand");
    assert!(!message.contains('{'), "a placeholder was left: {message}");
}

#[test]
fn a_choice_of_the_user_is_what_the_message_tells_them_to_undo() {
    let message = body(&FailureText::default(), "Local App", WINDOWS_BUILD, &failure(&[(Backends::GL, "no adapter")], true), None);
    assert!(message.starts_with("Local App did not open: the chosen graphics could not draw its window.\n"), "{message}");
    assert!(!message.contains("none of the graphics drivers"), "the others were not tried: {message}");
    assert!(message.contains("Remove it and open Local App again"), "{message}");
    assert!(!message.contains("To choose the graphics by hand"), "{message}");
    assert!(!message.contains("this file"), "no record, no path: {message}");
}

#[test]
fn an_apps_own_text_replaces_every_line() {
    let own = FailureText {
        title: "O {app} não abriu".into(),
        summary: "resumo do {app}".into(),
        summary_chosen: "resumo da escolha".into(),
        tried: "tentativas".into(),
        driver: "driver".into(),
        driver_elsewhere: "sistema".into(),
        by_hand: "à mão: {backends}".into(),
        chosen: "escolhido".into(),
        record: "registro".into(),
    };
    let failed = failure(&[(Backends::DX12, "erro")], false);
    let message = body(&own, "Local Keys", WINDOWS_BUILD, &failed, Some(Path::new("arquivo.log")));
    assert_eq!(message, "resumo do Local Keys\n\ntentativas\n- DirectX 12: erro\n\ndriver\n\nregistro\narquivo.log");
    assert_eq!(filled(&own.title, "Local Keys", WINDOWS_BUILD), "O Local Keys não abriu");
    let chosen = body(&own, "Local Keys", WINDOWS_BUILD, &failure(&[(Backends::DX12, "erro")], true), None);
    assert_eq!(chosen, "resumo da escolha\n\ntentativas\n- DirectX 12: erro\n\ndriver\n\nescolhido");
    let linux = body(&own, "Local Keys", LINUX_BUILD, &failure(&[(LINUX_BUILD, "erro")], false), None);
    assert_eq!(linux, "resumo do Local Keys\n\ntentativas\n- Vulkan, OpenGL: erro\n\nsistema\n\nà mão: gl, vulkan");
}

#[test]
fn an_error_takes_one_short_line() {
    let long = format!("first line\n  second\tline {}", "x".repeat(1000));
    let message = body(&FailureText::default(), "Local App", WINDOWS_BUILD, &failure(&[(Backends::DX12, &long)], false), None);
    let line = message.lines().find(|line| line.starts_with("- DirectX 12: ")).expect("the attempt");
    assert!(line.starts_with("- DirectX 12: first line second line xxx") && line.ends_with('…'), "{line}");
    assert!(line.chars().count() < 260, "{} characters", line.chars().count());
}

#[test]
fn backends_have_the_names_people_know() {
    assert_eq!(names(Backends::DX12), "DirectX 12");
    assert_eq!(names(Backends::DX12 | Backends::GL), "DirectX 12, OpenGL");
    assert_eq!(names(Backends::VULKAN | Backends::GL), "Vulkan, OpenGL");
    assert_eq!(names(Backends::METAL), "Metal");
    assert_eq!(names(Backends::empty()), "the app's own instance");
}

#[test]
fn the_values_offered_by_hand_are_ones_the_build_takes() {
    for (enabled, expected) in [(WINDOWS_BUILD, "dx12, gl"), (LINUX_BUILD, "gl, vulkan"), (MAC_BUILD, "metal")] {
        assert_eq!(filled("{backends}", "", enabled), expected);
        for value in expected.split(", ") {
            assert!(env::named_backends(value, enabled).is_some(), "{value:?} of {expected:?}");
        }
    }
}

#[test]
fn each_system_gets_the_way_out_that_it_has() {
    let message = |enabled, tried, by_user| body(&FailureText::default(), "Local App", enabled, &failure(&[(tried, "no adapter")], by_user), None);
    for (enabled, windows) in [(WINDOWS_BUILD, true), (LINUX_BUILD, false), (MAC_BUILD, false)] {
        for by_user in [false, true] {
            let message = message(enabled, enabled, by_user);
            assert_eq!(message.contains("Windows"), windows, "{message}");
            assert_eq!(message.contains("Updating the system usually solves this"), !windows, "{message}");
        }
    }
    let linux = message(LINUX_BUILD, LINUX_BUILD, false);
    assert!(linux.contains("set the environment variable WGPU_BACKEND to one of gl, vulkan and open Local App again."), "{linux}");
    let mac = message(MAC_BUILD, MAC_BUILD, false);
    assert!(!mac.contains("WGPU_BACKEND"), "Metal is all there is, and it failed: {mac}");
}

#[test]
fn on_windows_nothing_that_failed_is_offered_and_vulkan_never_is() {
    let (dx12, gl) = (Backends::DX12, Backends::GL);
    for tried in [&[dx12, gl][..], &[dx12, dx12 | gl], &[dx12 | gl, dx12], &[dx12 | gl], &[gl, dx12], &[gl]] {
        let attempts: Vec<_> = tried.iter().map(|backends| (*backends, "no luck")).collect();
        let message = body(&FailureText::default(), "Local App", WINDOWS_BUILD, &failure(&attempts, false), None);
        assert!(!message.contains("WGPU_BACKEND") && !message.to_lowercase().contains("vulkan"), "{tried:?}: {message}");
    }
    assert!(env::named_backends("vulkan", WINDOWS_BUILD).is_some(), "whoever sets it still gets it");
}

#[test]
fn an_apps_own_instance_is_not_a_choice_of_backends() {
    for enabled in [WINDOWS_BUILD, LINUX_BUILD, MAC_BUILD] {
        let message = body(&FailureText::default(), "Local App", enabled, &failure(&[(Backends::empty(), "no adapter")], false), None);
        assert!(message.contains("\n\nWhat was tried:\n- no adapter\n\n"), "{message}");
        assert!(!message.contains("WGPU_BACKEND") && !message.contains("default"), "{message}");
    }
}

#[test]
fn this_build_has_something_to_offer() {
    let enabled = eframe::wgpu::Instance::enabled_backend_features();
    assert!(!filled("{backends}", "", enabled).is_empty(), "{enabled:?}");
}

#[test]
fn every_line_goes_through_the_apps_catalog() {
    let english = FailureText::default();
    let FailureText { title, summary, summary_chosen, tried, driver, driver_elsewhere, by_hand, chosen, record } =
        english.clone().translated(|source| format!("[{source}]"));
    let translated = [title, summary, summary_chosen, tried, driver, driver_elsewhere, by_hand, chosen, record];
    let FailureText { title, summary, summary_chosen, tried, driver, driver_elsewhere, by_hand, chosen, record } = english;
    let sources = [title, summary, summary_chosen, tried, driver, driver_elsewhere, by_hand, chosen, record];
    assert_eq!(translated, sources.map(|source| format!("[{source}]")));
}
