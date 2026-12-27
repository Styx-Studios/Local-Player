//! Which picture to decode next, when the decoder cannot keep up with the sound.
//!
//! The sound never waits. On time, every picture is asked for, one after the other. Late, the decoder is asked for
//! one further ahead and may leave out the pictures in between that no other needs
//! ([`filmcraft_media::cancel::with_catch_up`]); later still, for the one that is due now, which starts again at a
//! later keyframe when there is one on the way. What is asked for is always a picture of the film with its own time,
//! so nothing wrong is ever shown: only fewer pictures.
//!
//! Where the keyframes are is not known here (`MediaSource` does not say), so a film with no picture to leave out has
//! its delay limited by the distance between them, and not by much less.

/// Late by less than this is on time: the jitter of the clock, and what the presentation calls late.
const LATE: f64 = crate::video::present::LATE_WINDOW;

/// Late by more than this, the next picture is the one that is due.
const JUMP_AT: f64 = 1.0;

/// The same, in pictures: the fork decodes through a keyframe up to 48 pictures ahead instead of starting again at it,
/// so a shorter jump saves nothing.
const JUMP_AT_PICTURES: f64 = 96.0;

/// A jump that found no keyframe on the way costs what decoding everything did, with the picture frozen meanwhile:
/// each one that did not help makes the next wait this much longer, up to [`JUMP_AT_MOST`].
const JUMP_LATER: f64 = 1.5;
const JUMP_AT_MOST: f64 = 16.0;

/// A jump helped when what is left of the delay is less than this much of it.
const HELPED: f64 = 0.75;

/// Skipping this many pictures at least, this many times in a row, with every one of them decoded all the same: this
/// film has none to leave out, and it is better to show them.
const TELLING_SKIP: usize = 3;
const USELESS_SKIPS: u32 = 8;

/// The next picture to ask for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Ask {
    /// Its time, in seconds.
    pub at: f64,
    /// How many before it are given up.
    pub skipped: usize,
}

impl Ask {
    pub(super) const fn exactly(at: f64) -> Self {
        Self { at, skipped: 0 }
    }
}

#[derive(Debug, Default)]
pub(super) struct CatchUp {
    /// Where the next jump is, once one did not help.
    jump_at: Option<f64>,
    /// The delay before the jump just made, until it is known whether it helped.
    jumped: Option<f64>,
    useless: u32,
}

impl CatchUp {
    /// The picture to ask for when the next one in order is at `pos`, the clock says `clock`, there is one every `step`
    /// seconds and the last is at `last` (when the file says).
    pub(super) fn next(&mut self, pos: f64, clock: f64, step: f64, last: Option<f64>) -> Ask {
        let late = clock - pos;
        if !late.is_finite() || late <= LATE || step <= 0.0 {
            *self = Self::default();
            return Ask::exactly(pos);
        }
        let first = JUMP_AT.max(JUMP_AT_PICTURES * step);
        if let Some(before) = self.jumped.take() {
            self.jump_at = (late > before * HELPED).then(|| (self.jump_at.unwrap_or(first) * JUMP_LATER).min(JUMP_AT_MOST.max(first)));
        }
        // Up to the picture on the screen at `clock`, and no further than the last one.
        let due = late.min(last.map_or(late, |last| (last - pos).max(0.0)));
        let due = (due / step + 1e-6).floor() as usize;
        let skipped = if late > self.jump_at.unwrap_or(first) {
            self.jumped = Some(late);
            due
        } else if self.useless < USELESS_SKIPS {
            // One in two when it starts to be late, one in three at twice that, and so on.
            due.min((late / LATE) as usize)
        } else {
            0
        };
        Ask { at: pos + skipped as f64 * step, skipped }
    }

    /// `ask` took decoding `pictures` of them.
    pub(super) fn decoded(&mut self, ask: Ask, pictures: u64) {
        if self.jumped.is_some() || ask.skipped < TELLING_SKIP {
            return;
        }
        self.useless = if pictures > ask.skipped as u64 { self.useless + 1 } else { 0 };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FPS: f64 = 60.0;
    const STEP: f64 = 1.0 / FPS;

    /// Plays 60 s with a decoder that takes `cost` seconds for each picture it cannot leave out: one in `needed` is
    /// needed by the others, and there is a keyframe every `gop`. Returns the worst delay after the first 5 s, the
    /// longest time with the same picture, and how many were shown.
    fn play(cost: f64, needed: usize, gop: usize) -> (f64, f64, usize) {
        let (mut catch_up, mut wall, mut next) = (CatchUp::default(), 0.0f64, 0usize);
        let (mut worst, mut frozen, mut shown, mut last_shown) = (0.0f64, 0.0f64, 0, 0.0f64);
        while wall < 60.0 {
            let ask = catch_up.next(next as f64 * STEP, wall, STEP, None);
            let target = next + ask.skipped;
            assert!((ask.at - target as f64 * STEP).abs() < 1e-6, "a picture of the film");
            // As the fork does: a keyframe more than 48 pictures ahead is worth starting again from.
            let key = target / gop * gop;
            let from = if key > next + 48 { key } else { next };
            let decoded = (from..target).filter(|n| n % needed == 0 || n % gop == 0).count() + 1;
            catch_up.decoded(ask, decoded as u64);
            wall += decoded as f64 * cost;
            next = target + 1;
            if wall > 5.0 {
                worst = worst.max(wall - ask.at);
                frozen = frozen.max(wall - last_shown);
            }
            last_shown = wall;
            shown += 1;
            // On time: the pacing waits for the clock.
            wall = wall.max(next as f64 * STEP - 0.25);
        }
        (worst, frozen, shown)
    }

    /// A decoder that gives 50 pictures a second for a film of 60: as it was, a minute later it was 10 s late.
    #[test]
    fn a_decoder_a_little_slow_does_not_fall_behind() {
        for cost in [1.0 / 50.0, 1.0 / 42.0] {
            let (worst, frozen, shown) = play(cost, 2, 250);
            assert!(worst < 0.7, "{worst:.2} s late");
            assert!(frozen < 0.2, "{frozen:.2} s with the same picture");
            assert!(shown > 15 * 60, "only {shown} pictures");
        }
    }

    /// Nothing can be left out (no B pictures): the keyframes are what is left, and between them everything is shown.
    #[test]
    fn a_decoder_with_nothing_to_leave_out_goes_from_keyframe_to_keyframe() {
        for (cost, gop, limit) in [(1.0 / 50.0, 60, 2.0), (1.0 / 50.0, 250, 5.0), (1.0 / 30.0, 120, 4.0)] {
            let (worst, _, _) = play(cost, 1, gop);
            assert!(worst < limit, "{worst:.2} s late with a keyframe every {gop}");
        }
        let (_, _, shown) = play(1.0 / 50.0, 1, 60);
        assert!(shown > 35 * 60, "only {shown} pictures");
    }

    #[test]
    fn a_decoder_that_keeps_up_shows_everything() {
        let (worst, _, shown) = play(1.0 / 120.0, 1, 250);
        assert!(worst <= 0.0, "{worst:.2} s late");
        assert!(shown >= 60 * 60, "{shown} pictures");
    }

    #[test]
    fn on_time_the_next_picture_is_the_next_picture() {
        let mut catch_up = CatchUp::default();
        for clock in [0.0, 1.0, 1.0 + LATE - 0.001, f64::NAN, f64::INFINITY] {
            assert_eq!(catch_up.next(1.0, clock, STEP, None), Ask::exactly(1.0), "{clock}");
        }
    }

    #[test]
    fn late_it_skips_a_few_and_very_late_all_that_is_due() {
        let mut catch_up = CatchUp::default();
        assert_eq!(catch_up.next(10.0, 10.2, 0.02, None).skipped, 1);
        assert_eq!(catch_up.next(10.0, 10.5, 0.02, None).skipped, 3);
        let ask = catch_up.next(10.0, 13.0, 0.02, None);
        assert_eq!(ask.skipped, 150);
        assert!((ask.at - 13.0).abs() < 1e-9);
    }

    /// The picture is never one the clock has not reached.
    #[test]
    fn it_never_goes_ahead_of_the_clock() {
        for late in 1..400 {
            let clock = 10.0 + f64::from(late) * 0.01;
            let ask = CatchUp::default().next(10.0, clock, 0.04, None);
            assert!(ask.at <= clock + 1e-6, "{clock}: {ask:?}");
        }
    }

    /// The clock ran past the end: the last picture, not one that does not exist.
    #[test]
    fn it_stops_at_the_last_picture() {
        let ask = CatchUp::default().next(1.0, 1000.0, 0.04, Some(2.0));
        assert_eq!(ask.skipped, 25);
        assert_eq!(CatchUp::default().next(2.0, 1000.0, 0.04, Some(2.0)), Ask::exactly(2.0));
    }

    /// Jumps that find no keyframe on the way freeze the picture for nothing: each waits longer than the one before,
    /// and one that helps starts over.
    #[test]
    fn a_jump_that_did_not_help_waits_longer() {
        let mut catch_up = CatchUp::default();
        assert_eq!(catch_up.next(0.0, 2.0, 0.02, None).skipped, 100, "a jump");
        assert!(catch_up.next(2.0, 4.1, 0.02, None).skipped < 20, "it did not help: not again at once");
        assert!(catch_up.next(2.3, 5.4, 0.02, None).skipped > 100, "half as late again");
        assert!(catch_up.next(5.4, 5.7, 0.02, None).skipped < 5);
        assert!(catch_up.next(5.5, 7.5, 0.02, None).skipped > 90, "it helped: back to the first limit");
    }
}
