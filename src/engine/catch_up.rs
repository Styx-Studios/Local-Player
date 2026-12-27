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

/// This many pictures skipped in a row, and every one of them decoded all the same: this film has none to leave out, and
/// it is better to show them. They are what is lost to find out, so they are not many: a film that has some has one in
/// each two or three.
const IN_VAIN: usize = 4;

/// Once one was in vain, this many are skipped at a time: skipping one, from the wrong one of each pair, a film with one in
/// two seems to have none.
const TRY_WITH: usize = 3;

/// Then one try after so many pictures, as another part of the film may have some to leave out, and twice as many each time
/// up to so many. Even numbers, for the decoder so slow that it skips only one: the next try is then from the other one of
/// the pair.
const TRY_AGAIN: u32 = 120;
const TRY_AT_LEAST: u32 = 480;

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

/// What the decoder did for a picture, by the counters of the fork.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Work {
    /// The pictures it was given.
    pub decoded: u64,
    /// And those that were not, because they were late and no other needed them.
    pub left_out: u64,
}

#[derive(Debug)]
pub(super) struct CatchUp {
    /// Seconds spent decoding, the pictures asked for and those decoded in them: the older, the less they count.
    spent: f64,
    asked: f64,
    decoded: f64,
    /// Pictures skipped since the decoder last left one out.
    in_vain: usize,
    /// Pictures asked for since the skips proved useless.
    shown: u32,
    /// And how many of them the next try waits for.
    wait: u32,
    /// The file called keyframe a picture that needed the ones before it: it is not believed again.
    misled: bool,
}

impl Default for CatchUp {
    fn default() -> Self {
        Self { spent: 0.0, asked: 0.0, decoded: 0.0, in_vain: 0, shown: 0, wait: TRY_AGAIN, misled: false }
    }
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
        if self.in_vain >= IN_VAIN {
            self.shown += 1;
            if self.shown < self.wait {
                return Ask::exactly(pos);
            }
            (self.shown, self.wait) = (0, (self.wait * 2).min(TRY_AT_LEAST));
            self.in_vain = IN_VAIN - 1;
        }
        // One in two when it starts to be late, one in three at twice that, and so on. In doubt, enough to tell.
        let wanted = if self.in_vain > 0 { TRY_WITH } else { (late / LATE) as usize };
        let skipped = due.min(wanted).min(self.at_once().saturating_sub(1));
        Ask { at: pos + skipped as f64 * step, skipped, keyframe: false }
    }

    /// How many pictures the decoder goes through in [`PICTURE_EVERY`].
    fn at_once(&self) -> usize {
        // Formats whose pictures stand alone don't count them: there, one is decoded for each that is asked for.
        let pictures = self.decoded.max(self.asked);
        if self.spent > 0.0 { (PICTURE_EVERY * pictures / self.spent + 1e-6) as usize } else { 1 }
    }

    /// `ask` took this `work` of the decoder, and `took` so long.
    pub(super) fn decoded(&mut self, ask: Ask, work: Work, took: Duration) {
        self.spent = self.spent * FADING + took.as_secs_f64();
        self.asked = self.asked * FADING + 1.0;
        self.decoded = self.decoded * FADING + work.decoded as f64;
        if ask.keyframe {
            self.misled = work.decoded > GOES_THROUGH as u64;
        } else if work.left_out > 0 {
            (self.in_vain, self.shown, self.wait) = (0, 0, TRY_AGAIN);
        } else if work.decoded > 1 {
            // With one, or none, the pictures stand alone, and those that were skipped cost nothing.
            self.in_vain += ask.skipped;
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
        /// Pictures given up since the start, but for the jumps to a keyframe, and those that were asked for.
        given_up: usize,
        asked: usize,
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
        let (mut went, mut last_shown) = (Went { late: 0.0, frozen: 0.0, shown: 0, given_up: 0, asked: 0 }, 0.0f64);
        while wall < 120.0 {
            let ask = rule(&mut catch_up, next as f64 * step, wall, &keyframe);
            let target = next + ask.skipped;
            assert!((ask.at - target as f64 * step).abs() < 1e-6, "a picture of the film");
            // As the fork does: a keyframe more than 48 pictures ahead is worth starting again from.
            let key = target / gop * gop;
            let from = if key > next + GOES_THROUGH { key } else { next };
            let decoded = (from..target).filter(|n| n % needed == 0 || n % gop == 0).count() + 1;
            let took = decoded as f64 / pace;
            let left_out = (target + 1 - from - decoded) as u64;
            catch_up.decoded(ask, Work { decoded: decoded as u64, left_out }, Duration::from_secs_f64(took));
            wall += took;
            next = target + 1;
            went.asked += 1;
            went.given_up += if ask.keyframe { 0 } else { ask.skipped };
            if wall > 5.0 {
                (went.late, went.frozen) = (went.late.max(wall - ask.at), went.frozen.max(wall - last_shown));
                went.shown += 1;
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

    /// From the first second, and however slow the decoder: a picture given up when none can be left out is one that was
    /// decoded and not shown. At 4K, by the graphics card, the first three seconds of such a film had a third of theirs.
    #[test]
    fn a_film_with_nothing_to_leave_out_is_known_at_once() {
        for case in NOTHING_TO_LEAVE_OUT.into_iter().chain([case(8.0, 60.0, 1, ONE), case(11.0, 60.0, 1, 250), case(57.0, 60.0, 1, 250)]) {
            for told in [true, false] {
                let now = now(case, told);
                assert!(now.given_up <= 10 + now.asked / 120, "{case:?} {told}: {now:?}");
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

    /// It was given this many, and left none out.
    const fn all(decoded: u64) -> Work {
        Work { decoded, left_out: 0 }
    }

    /// One that has shown it decodes 60 pictures a second.
    fn at_sixty() -> CatchUp {
        let mut catch_up = CatchUp::default();
        catch_up.decoded(Ask::exactly(0.0), all(60), Duration::from_secs(1));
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

    /// Pictures that stand alone are decoded one at a time, and all that is skipped is time saved.
    #[test]
    fn in_a_film_of_keyframes_every_skip_is_worth_it() {
        let mut catch_up = at_sixty();
        for n in 0..100 {
            let ask = catch_up.next(f64::from(n), f64::from(n) + 0.5, STEP, None, unknown);
            assert_eq!(ask.skipped, 3, "{n}");
            catch_up.decoded(ask, all(1), Duration::from_millis(16));
        }
    }

    /// The decoder takes them in handfuls, and gives them later: how many it was given for one picture says nothing.
    #[test]
    fn a_decoder_that_works_in_handfuls_is_known_all_the_same() {
        let (mut catch_up, mut given_up) = (at_sixty(), 0);
        for n in 0..100 {
            let ask = catch_up.next(f64::from(n), f64::from(n) + 0.5, STEP, None, unknown);
            given_up += ask.skipped;
            catch_up.decoded(ask, all([3, 5][n as usize % 2]), Duration::from_millis(66));
        }
        assert_eq!(given_up, 6, "two tries");
    }

    /// An hour with none to leave out, and then a part of the film that has some: it is not another hour until it is found.
    #[test]
    fn a_film_that_changes_is_tried_again_soon() {
        let mut catch_up = at_sixty();
        let skips_after = |catch_up: &mut CatchUp, left_out: u64| {
            let ask = catch_up.next(1.0, 1.5, STEP, None, unknown);
            catch_up.decoded(ask, Work { decoded: 2, left_out: left_out.min(ask.skipped as u64) }, Duration::from_millis(33));
            ask.skipped > 0
        };
        for _ in 0..200_000 {
            skips_after(&mut catch_up, 0);
        }
        let first = (1..).find(|_| skips_after(&mut catch_up, 1));
        assert!(first.is_some_and(|asked| asked <= 480), "after {first:?} pictures");
        assert!((0..100).all(|_| skips_after(&mut catch_up, 1)), "and it goes on");
    }

    /// One picture in two can be left out, and the decoder only has time to skip one: it starts from the wrong one of the
    /// pair, where all are decoded all the same, and finds the right one.
    #[test]
    fn a_very_slow_decoder_finds_the_pictures_to_leave_out() {
        let mut catch_up = CatchUp::default();
        catch_up.decoded(Ask::exactly(0.0), all(8), Duration::from_secs(1));
        let (mut n, mut left_out) = (2u32, 0);
        for _ in 0..500 {
            let at = f64::from(n) * STEP;
            let ask = catch_up.next(at, at + 5.0, STEP, None, unknown);
            assert!(ask.skipped <= 1, "{ask:?}");
            let work = Work { decoded: 2, left_out: 0 };
            // The odd ones are those that no other needs.
            let work = if ask.skipped == 1 && n % 2 == 1 { Work { decoded: 1, left_out: 1 } } else { work };
            catch_up.decoded(ask, work, Duration::from_millis(125 * work.decoded));
            left_out += work.left_out;
            n += 1 + ask.skipped as u32;
        }
        assert!(left_out > 300, "{left_out}");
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
        catch_up.decoded(ask, all(3), Duration::from_millis(50));
        let ask = catch_up.next(4.0, 8.0, STEP, None, |_, until| Some(until));
        assert!(ask.keyframe, "it was one");
        catch_up.decoded(ask, all(240), Duration::from_secs(4));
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
