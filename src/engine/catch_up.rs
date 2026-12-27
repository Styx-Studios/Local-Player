//! Which picture to decode next, when the decoder cannot keep up with the sound.
//!
//! The sound never waits. On time, every picture is asked for, one after the other. Late, the decoder is asked for
//! one further ahead and may leave out the pictures in between that no other needs
//! ([`filmcraft_media::cancel::with_catch_up`]); later still, for a keyframe, when the file says there is one between
//! the picture and the sound. What is asked for is always a picture of the film with its own time, so nothing wrong is
//! ever shown: only fewer pictures.
//!
//! The picture never stops to catch up: what is skipped at once is no more than the decoder, at the pace it has shown,
//! goes through in [`PICTURE_EVERY`]. A film with no picture to leave out and no keyframe ahead gets later and later, and
//! goes on moving.

use std::time::Duration;

/// Late by less than this is on time: the jitter of the clock, and what the presentation calls late.
const LATE: f64 = crate::video::present::LATE_WINDOW;

/// There is a new picture at least this often while it catches up, in seconds: what is skipped at once is measured so
/// that decoding all of it takes no longer. Under the half second that the eye takes for a stop, as the pace varies.
const PICTURE_EVERY: f64 = 0.35;

/// The fork goes on decoding through a keyframe up to this many samples ahead (`CONTINUE_THROUGH` in `gop.rs`), instead of
/// starting again at it: aiming at one so near costs all the pictures on the way.
const GOES_THROUGH: usize = 48;

/// And the decoder may be this many samples ahead of the picture it gave last: one for each of its threads.
const HELD: usize = 32;

/// Skipping this many pictures at least, this many times, with every one of them decoded all the same: this film has none
/// to leave out, and it is better to show them. Then one try each so many pictures, as another part of it may have some.
const TELLING_SKIP: usize = 3;
const USELESS_SKIPS: u32 = 8;
const TRY_AGAIN: u32 = 120;

/// How much what was measured before counts, at each new measure of the pace.
const FADING: f64 = 0.9;

/// The next picture to ask for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Ask {
    /// Its time, in seconds.
    pub at: f64,
    /// How many before it are given up.
    pub skipped: usize,
    /// It is a keyframe, which nothing before it is needed for.
    pub keyframe: bool,
}

impl Ask {
    pub(super) const fn exactly(at: f64) -> Self {
        Self { at, skipped: 0, keyframe: false }
    }
}

#[derive(Debug, Default)]
pub(super) struct CatchUp {
    /// Seconds spent decoding, the pictures asked for and those decoded in them: the older, the less they count.
    spent: f64,
    asked: f64,
    decoded: f64,
    useless: u32,
    /// Pictures shown since the skips proved useless.
    shown: u32,
    /// The file called keyframe a picture that needed the ones before it: it is not believed again.
    misled: bool,
}

impl CatchUp {
    /// The picture to ask for when the next one in order is at `pos`, the clock says `clock`, there is one every `step`
    /// seconds and the last is at `last` (when the file says). `keyframe` gives the time of the last keyframe after its
    /// first argument and up to the second, if the file knows of one.
    pub(super) fn next(&mut self, pos: f64, clock: f64, step: f64, last: Option<f64>, keyframe: impl FnOnce(f64, f64) -> Option<f64>) -> Ask {
        let late = clock - pos;
        if !late.is_finite() || late <= LATE || step <= 0.0 {
            return Ask::exactly(pos);
        }
        // Up to the picture on the screen at `clock`, and no further than the last one.
        let until = last.map_or(clock, |last| clock.min(last)).max(pos);
        let due = ((until - pos) / step + 1e-6).floor() as usize;
        let near = pos + (GOES_THROUGH + HELD) as f64 * step;
        if !self.misled
            && until > near
            && let Some(key) = keyframe(near, until).filter(|key| (near..=until).contains(key))
        {
            // On the steps the film is asked for by, and never before the keyframe: its time in the file is rounded.
            let skipped = ((key - pos) / step - 0.25).ceil().max(0.0) as usize;
            return Ask { at: key.max(pos + skipped as f64 * step), skipped, keyframe: true };
        }
        if self.useless >= USELESS_SKIPS {
            self.shown += 1;
            if self.shown < TRY_AGAIN {
                return Ask::exactly(pos);
            }
            self.shown = 0;
            self.useless = USELESS_SKIPS - 1;
        }
        // One in two when it starts to be late, one in three at twice that, and so on.
        let mut skipped = due.min((late / LATE) as usize).min(self.at_once().saturating_sub(1));
        if self.useless > 0 {
            skipped = skipped.min(TELLING_SKIP);
        }
        Ask { at: pos + skipped as f64 * step, skipped, keyframe: false }
    }

    /// How many pictures the decoder goes through in [`PICTURE_EVERY`].
    fn at_once(&self) -> usize {
        // Formats whose pictures stand alone don't count them: there, one is decoded for each that is asked for.
        let pictures = self.decoded.max(self.asked);
        if self.spent > 0.0 { (PICTURE_EVERY * pictures / self.spent + 1e-6) as usize } else { 1 }
    }

    /// `ask` took decoding `pictures` of them, in `took`.
    pub(super) fn decoded(&mut self, ask: Ask, pictures: u64, took: Duration) {
        self.spent = self.spent * FADING + took.as_secs_f64();
        self.asked = self.asked * FADING + 1.0;
        self.decoded = self.decoded * FADING + pictures as f64;
        if ask.keyframe {
            self.misled = pictures > GOES_THROUGH as u64;
        } else if ask.skipped >= TELLING_SKIP {
            self.useless = if pictures > ask.skipped as u64 { self.useless + 1 } else { 0 };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP: f64 = 1.0 / 60.0;
    /// A film with a single keyframe, at the start.
    const ONE: usize = usize::MAX;

    /// A decoder and a film.
    #[derive(Clone, Copy, Debug)]
    struct Case {
        /// Pictures of the film in a second, and how many of them the decoder gives in one.
        fps: f64,
        pace: f64,
        /// One picture in so many is needed by the others: 1 is a film with none to leave out.
        needed: usize,
        /// Pictures from one keyframe to the next.
        gop: usize,
    }

    const fn case(pace: f64, fps: f64, needed: usize, gop: usize) -> Case {
        Case { fps, pace, needed, gop }
    }

    /// How two minutes of it went, after the first 5 s.
    #[derive(Clone, Copy, Debug)]
    struct Went {
        /// The longest delay, and the longest time with the same picture.
        late: f64,
        frozen: f64,
        shown: usize,
    }

    /// Plays it with `rule` choosing the pictures; `told` is whether the file says where the keyframes are.
    fn play(case: Case, told: bool, mut rule: impl FnMut(&mut CatchUp, f64, f64, &dyn Fn(f64, f64) -> Option<f64>) -> Ask) -> Went {
        let Case { fps, pace, needed, gop } = case;
        let step = 1.0 / fps;
        let keyframe = |after: f64, until: f64| {
            let key = (until / step + 1e-6) as usize / gop * gop;
            Some(key as f64 * step).filter(|at| told && *at > after)
        };
        let (mut catch_up, mut wall, mut next) = (CatchUp::default(), 0.0f64, 0usize);
        let (mut went, mut last_shown) = (Went { late: 0.0, frozen: 0.0, shown: 0 }, 0.0f64);
        while wall < 120.0 {
            let ask = rule(&mut catch_up, next as f64 * step, wall, &keyframe);
            let target = next + ask.skipped;
            assert!((ask.at - target as f64 * step).abs() < 1e-6, "a picture of the film");
            // As the fork does: a keyframe more than 48 pictures ahead is worth starting again from.
            let key = target / gop * gop;
            let from = if key > next + GOES_THROUGH { key } else { next };
            let decoded = (from..target).filter(|n| n % needed == 0 || n % gop == 0).count() + 1;
            let took = decoded as f64 / pace;
            catch_up.decoded(ask, decoded as u64, Duration::from_secs_f64(took));
            wall += took;
            next = target + 1;
            if wall > 5.0 {
                went = Went { late: went.late.max(wall - ask.at), frozen: went.frozen.max(wall - last_shown), shown: went.shown + 1 };
            }
            last_shown = wall;
            // On time: the pacing waits for the clock.
            wall = wall.max(next as f64 * step - 0.25);
        }
        went
    }

    fn now(case: Case, told: bool) -> Went {
        play(case, told, |catch_up, pos, clock, keyframe| catch_up.next(pos, clock, 1.0 / case.fps, None, keyframe))
    }

    /// As it was up to 0.9.6: every picture, however late.
    fn before(case: Case) -> Went {
        play(case, false, |_, pos, _, _| Ask::exactly(pos))
    }

    const NOTHING_TO_LEAVE_OUT: [Case; 9] = [
        case(48.0, 60.0, 1, 600),
        case(48.0, 60.0, 1, ONE),
        case(30.0, 60.0, 1, 120),
        case(30.0, 60.0, 1, ONE),
        case(50.0, 60.0, 1, 60),
        case(50.0, 60.0, 1, 250),
        case(20.0, 24.0, 1, 48),
        case(20.0, 24.0, 1, 250),
        case(5.0, 30.0, 1, 250),
    ];

    const SOME_TO_LEAVE_OUT: [Case; 5] =
        [case(50.0, 60.0, 2, 250), case(40.0, 60.0, 2, 250), case(30.0, 60.0, 2, 120), case(25.0, 60.0, 2, ONE), case(10.0, 60.0, 4, 250)];

    /// Whatever the film and the decoder, and whether or not the file knows its keyframes, the picture goes on moving, and
    /// it is never later than it was when nothing was skipped.
    #[test]
    fn catching_up_never_stops_the_picture() {
        for case in NOTHING_TO_LEAVE_OUT.into_iter().chain(SOME_TO_LEAVE_OUT) {
            for told in [true, false] {
                let (now, before) = (now(case, told), before(case));
                assert!(now.frozen < 0.5, "{case:?} {told}: {now:?}");
                assert!(now.late < before.late + 0.1, "{case:?} {told}: {now:?}, and before {before:?}");
            }
        }
    }

    /// Nothing can be left out (no B pictures: phones, screen recorders): nearly every picture that was shown before still
    /// is, and the delay is limited by the keyframes, when there are any.
    #[test]
    fn a_film_with_nothing_to_leave_out_loses_no_pictures_and_goes_to_the_keyframes() {
        for case in NOTHING_TO_LEAVE_OUT {
            for told in [true, false] {
                let (now, before) = (now(case, told), before(case));
                assert!(now.shown * 10 > before.shown * 9, "{case:?} {told}: {now:?}, and before {before:?}");
            }
            if case.gop != ONE {
                let now = now(case, true);
                // The nearest it can aim at, and what the sound gains on it until the next one.
                let limit = (GOES_THROUGH + HELD) as f64 / case.fps + case.gop as f64 / case.fps;
                assert!(now.late < limit, "{case:?}: {now:?}");
            }
        }
    }

    /// A decoder that gives 50 pictures a second for a film of 60: as it was, a minute later it was 10 s late.
    #[test]
    fn a_decoder_a_little_slow_does_not_fall_behind() {
        for pace in [50.0, 42.0] {
            for told in [true, false] {
                let went = now(case(pace, 60.0, 2, 250), told);
                assert!(went.late < 0.7, "{went:?}");
                assert!(went.frozen < 0.2, "{went:?}");
                assert!(went.shown > 15 * 115, "{went:?}");
            }
        }
    }

    #[test]
    fn a_decoder_that_keeps_up_shows_everything() {
        let went = now(case(120.0, 60.0, 1, 250), true);
        assert!(went.late <= 0.0, "{went:?}");
        assert!(went.shown >= 60 * 115, "{went:?}");
    }

    /// One that has shown it decodes 60 pictures a second.
    fn at_sixty() -> CatchUp {
        let mut catch_up = CatchUp::default();
        catch_up.decoded(Ask::exactly(0.0), 60, Duration::from_secs(1));
        catch_up
    }

    fn unknown(_: f64, _: f64) -> Option<f64> {
        None
    }

    #[test]
    fn on_time_the_next_picture_is_the_next_picture() {
        for clock in [0.0, 1.0, 1.0 + LATE - 0.001, f64::NAN, f64::INFINITY] {
            assert_eq!(at_sixty().next(1.0, clock, STEP, None, unknown), Ask::exactly(1.0), "{clock}");
        }
    }

    #[test]
    fn the_later_it_is_the_more_it_skips_up_to_what_the_decoder_does_at_once() {
        let skipped = |clock| at_sixty().next(10.0, clock, 0.02, None, unknown).skipped;
        assert_eq!(skipped(10.2), 1);
        assert_eq!(skipped(10.5), 3);
        assert_eq!(skipped(13.0), 20);
        assert_eq!(skipped(1000.0), 20, "a third of a second of decoding, however late");
        assert_eq!(CatchUp::default().next(10.0, 13.0, 0.02, None, unknown).skipped, 0, "how fast it decodes is not known yet");
    }

    /// Only one that is ahead of the picture and that the sound has reached, and never a time before it, which would be
    /// that of the picture before.
    #[test]
    fn it_jumps_to_a_keyframe_on_the_way() {
        let ask = at_sixty().next(10.0, 14.0, STEP, None, |after, until| {
            assert!((after - (10.0 + 80.0 * STEP)).abs() < 1e-9 && until == 14.0, "{after} {until}");
            Some(12.5)
        });
        assert_eq!((ask.skipped, ask.keyframe), (150, true));
        assert!((ask.at - 12.5).abs() < 1e-9);
        // In a file with times in milliseconds.
        for (key, skipped) in [(12.333, 140), (12.367, 142)] {
            let ask = at_sixty().next(10.0, 14.0, STEP, None, |_, _| Some(key));
            assert_eq!((ask.skipped, ask.keyframe), (skipped, true));
            assert!(ask.at >= key && ask.at - key < 0.001, "{key}: {ask:?}");
        }
        for not_there in [9.0, 11.0, 14.1, f64::NAN] {
            assert!(!at_sixty().next(10.0, 14.0, STEP, None, |_, _| Some(not_there)).keyframe, "{not_there}");
        }
        assert!(!at_sixty().next(10.0, 11.0, STEP, None, |_, _| panic!("too near to be worth asking")).keyframe);
    }

    /// An index that marks what is not a keyframe stops the picture once, not at each jump.
    #[test]
    fn a_file_wrong_about_its_keyframes_is_not_believed_twice() {
        let mut catch_up = at_sixty();
        let ask = catch_up.next(0.0, 4.0, STEP, None, |_, until| Some(until));
        assert!(ask.keyframe);
        catch_up.decoded(ask, 3, Duration::from_millis(50));
        let ask = catch_up.next(4.0, 8.0, STEP, None, |_, until| Some(until));
        assert!(ask.keyframe, "it was one");
        catch_up.decoded(ask, 240, Duration::from_secs(4));
        assert!(!catch_up.next(8.0, 12.0, STEP, None, |_, until| Some(until)).keyframe);
    }

    /// The picture is never one the clock has not reached.
    #[test]
    fn it_never_goes_ahead_of_the_clock() {
        for late in 1..400 {
            let clock = 10.0 + f64::from(late) * 0.01;
            let ask = at_sixty().next(10.0, clock, 0.04, None, unknown);
            assert!(ask.at <= clock + 1e-6, "{clock}: {ask:?}");
        }
    }

    /// The clock ran past the end: the last picture, not one that does not exist.
    #[test]
    fn it_stops_at_the_last_picture() {
        assert_eq!(at_sixty().next(1.0, 1000.0, 0.1, Some(2.0), unknown).skipped, 10);
        assert_eq!(at_sixty().next(2.0, 1000.0, 0.04, Some(2.0), unknown), Ask::exactly(2.0));
        assert_eq!(at_sixty().next(3.0, 1000.0, 0.04, Some(2.0), unknown), Ask::exactly(3.0));
        let ask = at_sixty().next(0.0, 1000.0, STEP, Some(20.0), |_, until| Some(until));
        assert!(ask.keyframe && (ask.at - 20.0).abs() < 1e-6, "{ask:?}");
    }
}
