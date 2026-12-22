//! Guards for the pointer fixes this branch carries on top of winit 0.30.13.
//!
//! Each test checks that a fix is still in the source, or runs its policy where that is plain
//! Rust, and fails if a rebase drops it. When a winit release carries an equivalent fix, drop the
//! patch together with its test.

use std::path::Path;

/// The source with `\n` line endings: a Windows checkout has `\r\n` (`* text=auto`), and some
/// tests match code that spans lines.
fn source(path: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/platform_impl").join(path);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("{}: {err}", path.display()))
        .replace("\r\n", "\n")
}

/// The text after `start`, up to the first `end`.
fn section<'a>(text: &'a str, start: &str, end: &str) -> &'a str {
    let (_, rest) = text.split_once(start).unwrap_or_else(|| panic!("`{start}` not found"));
    rest.split_once(end).map_or(rest, |(body, _)| body)
}

#[test]
fn macos_title_bar_drags_reach_the_app() {
    // NSView answers YES to `mouseDownCanMoveWindow` for a view that isn't opaque. With a
    // transparent title bar over a full-size content view, AppKit then moved the window for any
    // drag that began in the title-bar band, before the app saw it, so tabs drawn there could not
    // be dragged. The view answers with the window's `movable_by_window_background` (NO unless
    // asked); apps move the window from their own title bar with `drag_window`
    // (storytold/pdfcraft#2347).
    let view = source("macos/view.rs");
    let method = section(&view, "#[method(mouseDownCanMoveWindow)]", "\n        }\n");
    assert!(
        method.contains("self.ivars().movable_by_window_background"),
        "mouseDownCanMoveWindow doesn't follow the window's setting"
    );
    let delegate = source("macos/window_delegate.rs");
    assert!(
        delegate.contains("attrs.platform_specific.movable_by_window_background,"),
        "the view isn't given the window's setting"
    );
}

// The scroll-phase policy is plain Rust over winit's own `TouchPhase`, so its tests run here.
#[cfg(wayland_platform)]
mod event {
    pub use winit::event::TouchPhase;
}
#[cfg(wayland_platform)]
#[path = "../src/platform_impl/linux/wayland/seat/pointer/scroll.rs"]
mod scroll;

#[test]
fn wayland_pixel_wheels_report_moved() {
    // winit 0.30.13 starts a finger gesture (`TouchPhase::Started`) for any axis event without
    // discrete steps, and only `axis_stop` ends it, which wheels need not send. A wheel, wheel tilt
    // or continuous source reporting only pixel deltas then left a gesture open, and egui
    // kept the modifiers it started with: Ctrl zoom stayed on after Ctrl was released. Such events
    // report `Moved`, under the rules `scroll::phase` tests (storytold/pdfcraft#1569).
    let pointer = source("linux/wayland/seat/pointer/mod.rs");
    let axis = section(&pointer, "PointerEventKind::Axis {", "pointer_data.phase = phase;");
    assert!(
        axis.contains("let phase = scroll::phase("),
        "axis events don't take their phase from the scroll source"
    );
}

// Which `WM_MOUSEMOVE` becomes `CursorMoved` is plain Rust, so its tests run here on every system.
#[path = "../src/platform_impl/windows/pointer_move.rs"]
mod pointer_move;

/// The code of `text`: `//` comments dropped and whitespace collapsed, so a guard compares
/// statements, not layout.
fn code(text: &str) -> String {
    text.lines()
        .map(|line| line.split_once("//").map_or(line, |(code, _)| code))
        .flat_map(str::split_whitespace)
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn windows_entering_moves_report_the_position() {
    // winit drops a `WM_MOUSEMOVE` to the position it already has (spurious moves). When a file
    // dialog covered a still pointer, `WM_MOUSELEAVE` sent `CursorLeft` (egui-winit forgets the
    // position) and the move back to the same point was dropped: the app got `CursorEntered`, which
    // carries no position, and egui dropped the next click (Local Mindmap, "Don't save" after a
    // failed open). A move that enters the window always reports `CursorMoved`.
    assert!(pointer_move::reports_moved(true, Some(&(4, 2)), &(4, 2)));
    let event_loop = source("windows/event_loop.rs");
    let mouse_move = code(section(&event_loop, "WM_MOUSEMOVE => {", "WM_MOUSELEAVE => {"));
    assert!(
        mouse_move.contains(
            "let kind = get_pointer_move_kind(window, mouse_was_inside_window, x, y); let entered \
             = matches!(kind, PointerMoveKind::Enter); match kind {"
        ),
        "the entry isn't taken from the move's own classification, before the flags change"
    );
    assert!(
        mouse_move.contains(
            "let mut w = userdata.window_state_lock(); cursor_moved = \
             super::pointer_move::reports_moved( entered, w.mouse.last_position.as_ref(), \
             &position, ); w.mouse.last_position = Some(position); } if cursor_moved {"
        ),
        "WM_MOUSEMOVE doesn't report `CursorMoved` as `pointer_move::reports_moved` says"
    );
    // One `entered` and one assignment of `cursor_moved`: nothing overrides them in between.
    assert_eq!(mouse_move.matches("entered").count(), 2, "`entered` is set or used elsewhere");
    assert_eq!(mouse_move.matches("cursor_moved =").count(), 1, "`cursor_moved` is set elsewhere");
}

#[test]
fn windows_mouse_leave_forgets_the_position() {
    // `CursorLeft` makes egui-winit forget the position, so winit forgets it too: the next move,
    // at whatever point, reports `CursorMoved`. The entry rule above doesn't cover a leave whose
    // flag change failed (`set_cursor_flags` restores `IN_WINDOW` when `refresh_os_cursor` fails,
    // and `CursorLeft` is sent anyway): the next move is then no entry.
    let event_loop = source("windows/event_loop.rs");
    let leave = code(section(&event_loop, "WM_MOUSELEAVE => {", "WM_MOUSEWHEEL => {"));
    assert!(
        leave.contains(
            "let mut w = userdata.window_state_lock(); w.mouse.last_position = None; \
             w.mouse.set_cursor_flags("
        ),
        "WM_MOUSELEAVE doesn't forget the last position before `CursorLeft`"
    );
}
