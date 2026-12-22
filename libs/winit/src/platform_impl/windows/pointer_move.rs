//! Craft suite patch (W44): which `WM_MOUSEMOVE` is reported as `CursorMoved`, shared with the
//! regression tests (`tests/pointer_patches.rs`).

/// Whether a `WM_MOUSEMOVE` at `position` is reported as `CursorMoved`, given the position of the
/// previous one and whether this move enters the window.
///
/// Windows sends spurious moves to the position the window already has
/// (<https://devblogs.microsoft.com/oldnewthing/20031001-00/?p=42343>); those are dropped. A move
/// that enters the window always counts: the `CursorLeft` before it told the app the pointer was
/// gone, and `CursorEntered` carries no position, so without a `CursorMoved` the app has none until
/// the pointer moves again. That happens when the pointer comes back to the point it left from: a
/// file dialog opened over a still pointer and closed, or a synthetic click with no motion; egui
/// then drops the click. The other half of the rule is in `WM_MOUSELEAVE`, which forgets `last`
/// (`None` here), so the move after any `CursorLeft` counts, also when it is no entry because the
/// leave could not clear the window's `IN_WINDOW` flag.
pub(crate) fn reports_moved<P: PartialEq>(entered: bool, last: Option<&P>, position: &P) -> bool {
    entered || last != Some(position)
}

#[cfg(test)]
mod tests {
    use super::reports_moved;

    #[test]
    fn entering_at_the_last_position_counts() {
        // The pointer left (a file dialog covered it) and came back to the same point without
        // moving: the app was told `CursorLeft`, so it needs the position again.
        assert!(reports_moved(true, Some(&(10, 20)), &(10, 20)));
    }

    #[test]
    fn the_same_position_inside_does_not_count() {
        assert!(!reports_moved(false, Some(&(10, 20)), &(10, 20)));
    }

    #[test]
    fn a_new_or_first_position_counts() {
        assert!(reports_moved(false, Some(&(10, 20)), &(11, 20)));
        assert!(reports_moved(false, None, &(10, 20)));
        assert!(reports_moved(true, None, &(10, 20)));
    }
}
