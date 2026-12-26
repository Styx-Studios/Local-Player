//! Craft suite patch (S2): one report per phase for all the windows.

use winit::{event::SessionEndPhase, window::WindowId};

/// Tells the first report of each phase of a session's end from its repetitions.
///
/// The system reports every phase to every window of the app, but the app has one state to save.
#[derive(Default)]
pub(super) struct SessionEndPhases {
    /// The latest phase, and the window that reported it first.
    current: Option<(SessionEndPhase, WindowId)>,
}

impl SessionEndPhases {
    /// Whether this is the first report of `phase`.
    ///
    /// A window reports each phase once, so the same phase again from the window that opened it is
    /// a new round (a `Query` whose outcome never came), and counts.
    ///
    /// Only repetitions in a row are dropped. A system that took each window through `Query` and
    /// `Ending` before the next would have every one of them reported: that cannot be told from a
    /// new round, and saving once more is harmless, while missing the last chance to save is not.
    pub(super) fn is_new(&mut self, window_id: WindowId, phase: SessionEndPhase) -> bool {
        let repeated = self
            .current
            .is_some_and(|(current, first)| current == phase && first != window_id);
        if !repeated {
            self.current = Some((phase, window_id));
        }
        !repeated
    }
}

#[cfg(test)]
mod tests {
    use winit::{
        event::SessionEndPhase::{Cancelled, Ending, Query},
        window::WindowId,
    };

    use super::SessionEndPhases;

    #[test]
    fn each_phase_is_new_once_however_many_windows_report_it() {
        let [a, b, c] = [1_u64, 2, 3].map(WindowId::from);
        let mut phases = SessionEndPhases::default();
        // (window, phase) -> new
        let reports = [
            // Called off:
            (a, Query, true),
            (b, Query, false),
            (c, Query, false),
            (a, Cancelled, true),
            (b, Cancelled, false),
            (c, Cancelled, false),
            // A later one, asked of the windows in another order, for real:
            (b, Query, true),
            (a, Query, false),
            (c, Query, false),
            (c, Ending, true),
            (a, Ending, false),
            (b, Ending, false),
        ];
        for (i, (window, phase, new)) in reports.into_iter().enumerate() {
            assert_eq!(phases.is_new(window, phase), new, "report {i}: {phase:?}");
        }
    }

    #[test]
    fn windows_taken_through_the_phases_one_by_one_are_all_reported() {
        let [a, b] = [1_u64, 2].map(WindowId::from);
        let mut phases = SessionEndPhases::default();
        for (window, phase) in [(a, Query), (a, Ending), (b, Query), (b, Ending)] {
            assert!(phases.is_new(window, phase), "{window:?} {phase:?}");
        }
    }

    #[test]
    fn a_query_that_never_had_an_outcome_does_not_hide_the_next_one() {
        let [a, b] = [1_u64, 2].map(WindowId::from);
        let mut phases = SessionEndPhases::default();
        assert!(phases.is_new(a, Query));
        assert!(!phases.is_new(b, Query));
        assert!(phases.is_new(a, Query));
        assert!(!phases.is_new(b, Query));
        assert!(phases.is_new(a, Ending), "also without a new `Query`");
    }
}
