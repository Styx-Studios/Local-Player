//! Which speaker each decoded channel belongs to, and the mix down to two.
//!
//! Every decoder hands its channels over in an order of its own, and the count alone does not say
//! which is which: [`Layout`] is what the decoder that produced the samples is known to deliver.
//! One that cannot be told is [`Layout::unknown`]: its first two channels play, as they are, and
//! nothing is guessed about the rest.
//!
//! What each path delivers was read in its source, not assumed:
//!
//! | path | order |
//! |---|---|
//! | symphonia (WAV, AIFF, FLAC, ALAC, Vorbis files) | the bits of the stream's mask, lowest first |
//! | FilmCraft AAC, 3 to 7 channels | WAVE (`aac_to_wav_order`) |
//! | FilmCraft AAC, 8 channels | configuration 12 in WAVE order, 7 in the coded order: ambiguous |
//! | FilmCraft Opus, FLAC and Vorbis | WAVE, with the fixed layouts of RFC 7845 and the FLAC format |
//! | FilmCraft AC-3 and E-AC-3 | `L R C LFE Ls Rs` for 5.1; without the mode, 4 channels are ambiguous |
//! | Blu-ray LPCM | `L R C`, surrounds, LFE last |
//! | PCM in a container | no mask is handed over: 5.1 and 7.1 are taken as WAVE, the rest is ambiguous |

use symphonia::core::audio::Channels;

/// Most channels a layout describes; more than that is a layout of its own (ambisonics, stems).
const MAX_CHANNELS: usize = 8;

/// −3 dB, the level ITU-R BS.775 mixes the centre and the surrounds at.
const MINUS_3_DB: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// Where one channel goes in the mix. Side and back surrounds, and the fronts between the centre
/// and the sides of 7.1 wide, mix the same way, so they are one role.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Left,
    Right,
    Center,
    /// Low frequency effects: left out, as BS.775 does (its level is not calibrated for two speakers).
    Lfe,
    SurroundLeft,
    SurroundRight,
    /// One surround behind the listener: to both sides.
    BackCenter,
}

impl Role {
    /// What it adds to the left and to the right.
    fn gains(self) -> (f32, f32) {
        match self {
            Self::Left => (1.0, 0.0),
            Self::Right => (0.0, 1.0),
            Self::Center => (MINUS_3_DB, MINUS_3_DB),
            Self::Lfe => (0.0, 0.0),
            Self::SurroundLeft => (MINUS_3_DB, 0.0),
            Self::SurroundRight => (0.0, MINUS_3_DB),
            Self::BackCenter => (0.5, 0.5),
        }
    }
}

/// The channels of a [`super::decoder::Chunk`], in the order its samples are interleaved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Layout {
    channels: usize,
    /// The first `channels` are meant; `None` when nothing says which speaker is which.
    roles: Option<[Role; MAX_CHANNELS]>,
}

impl Layout {
    /// `channels` channels of which only the count is known: two are left and right.
    pub(super) const fn unknown(channels: usize) -> Self {
        Self { channels, roles: None }
    }

    fn of(roles: &[Role]) -> Self {
        let mut all = [Role::Lfe; MAX_CHANNELS];
        for (slot, role) in all.iter_mut().zip(roles) {
            *slot = *role;
        }
        Self { channels: roles.len(), roles: (roles.len() <= MAX_CHANNELS).then_some(all) }
    }

    pub(super) const fn count(self) -> usize {
        self.channels
    }

    /// More than two channels, and nobody knows which is which.
    pub(super) const fn is_guess(self) -> bool {
        self.channels > 2 && self.roles.is_none()
    }

    /// The channels of a symphonia buffer: its planes follow the mask's bits, lowest first.
    ///
    /// A WAV with no mask gets its first bits by count, which for 4, 5 and 7 channels names speakers
    /// that do not come in that company (a lone rear, a centre-left with no centre-right): a mask
    /// that is not the same on both sides is no layout. Neither is `L R C LFE`, which is what four
    /// channels without a mask get, quadraphonic files included.
    pub(super) fn from_symphonia(mask: Channels) -> Self {
        let channels = mask.count();
        if channels <= 2 {
            return Self::unknown(channels.max(1));
        }
        let unnamed_quad = Channels::FRONT_LEFT | Channels::FRONT_RIGHT | Channels::FRONT_CENTRE | Channels::LFE1;
        if mask == unnamed_quad {
            return Self::unknown(channels);
        }
        let mut roles = Vec::with_capacity(channels);
        for channel in mask.iter() {
            let role = match channel {
                Channels::FRONT_LEFT => Role::Left,
                Channels::FRONT_RIGHT => Role::Right,
                Channels::FRONT_CENTRE => Role::Center,
                Channels::LFE1 => Role::Lfe,
                Channels::REAR_LEFT | Channels::SIDE_LEFT | Channels::FRONT_LEFT_CENTRE => Role::SurroundLeft,
                Channels::REAR_RIGHT | Channels::SIDE_RIGHT | Channels::FRONT_RIGHT_CENTRE => Role::SurroundRight,
                Channels::REAR_CENTRE => Role::BackCenter,
                _ => return Self::unknown(channels),
            };
            roles.push(role);
        }
        let how_many = |role| roles.iter().filter(|r| **r == role).count();
        let even = how_many(Role::Left) == how_many(Role::Right) && how_many(Role::SurroundLeft) == how_many(Role::SurroundRight);
        if even && how_many(Role::Left) == 1 { Self::of(&roles) } else { Self::unknown(channels) }
    }

    /// The channels FilmCraft delivers for a stream it names `codec` (`AudioStreamInfo::codec`).
    pub(super) fn from_filmcraft(codec: &str, channels: usize) -> Self {
        use Role::{BackCenter as Cs, Center as C, Left as L, Lfe, Right as R, SurroundLeft as Ls, SurroundRight as Rs};
        let fixed = |by_count: [Option<&[Role]>; 6]| -> Option<Self> {
            channels.checked_sub(3).and_then(|i| by_count.get(i).copied().flatten()).map(Self::of)
        };
        let five_one: &[Role] = &[L, R, C, Lfe, Ls, Rs];
        let seven_one: &[Role] = &[L, R, C, Lfe, Ls, Rs, Ls, Rs];
        let known = if codec.starts_with("AAC") || codec == "HE-AAC" {
            fixed([Some(&[L, R, C]), Some(&[L, R, C, Cs]), Some(&[L, R, C, Ls, Rs]), Some(five_one), Some(&[L, R, C, Lfe, Cs, Ls, Rs]), None])
        } else if matches!(codec, "Opus" | "Vorbis" | "FLAC") {
            fixed([
                Some(&[L, R, C]),
                Some(&[L, R, Ls, Rs]),
                Some(&[L, R, C, Ls, Rs]),
                Some(five_one),
                Some(&[L, R, C, Lfe, Cs, Ls, Rs]),
                Some(seven_one),
            ])
        } else if matches!(codec, "AC-3" | "E-AC-3") {
            // The third of three is the centre, the single surround or the LFE, and of five the centre
            // or the LFE (2/2 with LFE, which nobody makes): to both sides is right for the first two
            // and harmless for the last. Of four, two are either a pair or not: that is not guessed.
            fixed([Some(&[L, R, C]), None, Some(&[L, R, C, Ls, Rs]), Some(five_one), None, None])
        } else if codec == "LPCM (Blu-ray)" {
            fixed([
                None,
                None,
                Some(&[L, R, C, Ls, Rs]),
                Some(&[L, R, C, Ls, Rs, Lfe]),
                Some(&[L, R, C, Ls, Ls, Rs, Rs]),
                Some(&[L, R, C, Ls, Ls, Rs, Rs, Lfe]),
            ])
        } else if codec.starts_with("PCM") {
            fixed([None, None, None, Some(five_one), None, Some(seven_one)])
        } else {
            None
        };
        known.unwrap_or(Self::unknown(channels))
    }

    /// Interleaved stereo of `samples`, interleaved in this layout.
    ///
    /// More than two channels are added up at the levels of ITU-R BS.775 and the sum is brought down by
    /// the largest it can reach, so full scale in every channel is still full scale out: a surround
    /// track plays lower than a stereo one, and never clips.
    pub(super) fn to_stereo(self, samples: &[f32]) -> Vec<f32> {
        match self.channels {
            0 => Vec::new(),
            1 => samples.iter().flat_map(|s| [*s, *s]).collect(),
            2 => samples.to_vec(),
            n => {
                let Some(roles) = self.roles else {
                    return samples.chunks_exact(n).flat_map(|frame| [frame[0], frame[1]]).collect();
                };
                let mut gains = [(0.0f32, 0.0f32); MAX_CHANNELS];
                for (gain, role) in gains.iter_mut().zip(roles.iter().take(n)) {
                    *gain = role.gains();
                }
                let most = gains.iter().fold((0.0f32, 0.0f32), |sum, g| (sum.0 + g.0, sum.1 + g.1));
                let level = 1.0 / most.0.max(most.1).max(1.0);
                let mut out = Vec::with_capacity(samples.len() / n * 2);
                for frame in samples.chunks_exact(n) {
                    let (mut left, mut right) = (0.0, 0.0);
                    for (s, gain) in frame.iter().zip(&gains) {
                        left += s * gain.0;
                        right += s * gain.1;
                    }
                    out.push(left * level);
                    out.push(right * level);
                }
                out
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One frame with a 1.0 in channel `at`, mixed.
    fn only(layout: Layout, at: usize) -> (f32, f32) {
        let mut frame = vec![0.0; layout.count()];
        frame[at] = 1.0;
        let out = layout.to_stereo(&frame);
        (out[0], out[1])
    }

    /// Where each channel is heard: `<` left only, `>` right only, `=` both alike, `.` nowhere.
    fn heard(layout: Layout) -> String {
        (0..layout.count())
            .map(|at| match only(layout, at) {
                (l, r) if l > 0.0 && r > 0.0 && (l - r).abs() < 1e-6 => '=',
                (l, 0.0) if l > 0.0 => '<',
                (0.0, r) if r > 0.0 => '>',
                (0.0, 0.0) => '.',
                _ => '?',
            })
            .collect()
    }

    /// The dialogue of a film sits in the centre, which used to be thrown away.
    #[test]
    fn the_centre_and_the_surrounds_are_heard() {
        let layout = Layout::from_filmcraft("AC-3", 6);
        assert_eq!(heard(layout), "<>=.<>");
        let (front, _) = only(layout, 0);
        let (centre, _) = only(layout, 2);
        assert!((centre / front - MINUS_3_DB).abs() < 1e-6, "the centre is 3 dB under the fronts");
    }

    #[test]
    fn full_scale_everywhere_does_not_clip() {
        for codec in ["AAC", "Opus", "AC-3", "LPCM (Blu-ray)", "PCM 24-bit"] {
            for n in 1..=9 {
                for sign in [1.0, -1.0] {
                    let out = Layout::from_filmcraft(codec, n).to_stereo(&vec![sign; n * 3]);
                    assert_eq!(out.len(), 6, "{codec} {n}");
                    assert!(out.iter().all(|s| s.abs() <= 1.0 + 1e-6), "{codec} {n}: {out:?}");
                }
            }
        }
    }

    /// The order differs from one decoder to the next: the LFE is the fourth channel of nearly all, and
    /// the last one of Blu-ray LPCM.
    #[test]
    fn each_decoder_has_its_own_order() {
        assert_eq!(heard(Layout::from_filmcraft("AAC", 3)), "<>=");
        assert_eq!(heard(Layout::from_filmcraft("AAC", 4)), "<>==");
        assert_eq!(heard(Layout::from_filmcraft("AAC (ADTS)", 5)), "<>=<>");
        assert_eq!(heard(Layout::from_filmcraft("HE-AAC", 6)), "<>=.<>");
        assert_eq!(heard(Layout::from_filmcraft("AAC", 7)), "<>=.=<>");
        assert_eq!(heard(Layout::from_filmcraft("Opus", 4)), "<><>");
        assert_eq!(heard(Layout::from_filmcraft("FLAC", 7)), "<>=.=<>");
        assert_eq!(heard(Layout::from_filmcraft("Vorbis", 8)), "<>=.<><>");
        assert_eq!(heard(Layout::from_filmcraft("E-AC-3", 5)), "<>=<>");
        assert_eq!(heard(Layout::from_filmcraft("LPCM (Blu-ray)", 6)), "<>=<>.");
        assert_eq!(heard(Layout::from_filmcraft("LPCM (Blu-ray)", 8)), "<>=<<>>.");
        assert_eq!(heard(Layout::from_filmcraft("PCM 16-bit", 6)), "<>=.<>");
    }

    /// Nothing is made up about a layout nobody declared: its first two channels, at full level.
    #[test]
    fn an_unknown_layout_plays_its_first_two_channels() {
        for (codec, n) in [("AAC", 8), ("AC-3", 4), ("PCM 16-bit", 4), ("DTS", 6), ("Opus", 9)] {
            let layout = Layout::from_filmcraft(codec, n);
            assert!(layout.is_guess(), "{codec} {n}");
            assert_eq!(only(layout, 0), (1.0, 0.0), "{codec} {n}");
            assert_eq!(only(layout, 1), (0.0, 1.0), "{codec} {n}");
            assert_eq!(heard(layout)[2..], ".".repeat(n - 2), "{codec} {n}");
        }
    }

    #[test]
    fn a_symphonia_mask_says_where_each_channel_goes() {
        let five_one =
            Channels::FRONT_LEFT | Channels::FRONT_RIGHT | Channels::FRONT_CENTRE | Channels::LFE1 | Channels::REAR_LEFT | Channels::REAR_RIGHT;
        assert_eq!(heard(Layout::from_symphonia(five_one)), "<>=.<>");
        let quad = Channels::FRONT_LEFT | Channels::FRONT_RIGHT | Channels::REAR_LEFT | Channels::REAR_RIGHT;
        assert_eq!(heard(Layout::from_symphonia(quad)), "<><>");
        let six_one = five_one | Channels::REAR_CENTRE;
        assert_eq!(heard(Layout::from_symphonia(six_one)), "<>=.<>=");
        assert_eq!(Layout::from_symphonia(Channels::FRONT_LEFT).count(), 1);
    }

    /// What symphonia makes up for a WAV that declares four, five or seven channels and no mask.
    #[test]
    fn a_mask_made_up_from_the_count_is_no_layout() {
        for n in [4, 5, 7] {
            let mask = Channels::from_bits_truncate((1 << n) - 1);
            let layout = Layout::from_symphonia(mask);
            assert_eq!(layout.count(), n);
            assert!(layout.is_guess(), "{n}: {layout:?}");
        }
    }

    #[test]
    fn mono_goes_to_both_sides_and_stereo_is_left_alone() {
        assert_eq!(Layout::unknown(1).to_stereo(&[0.5, -0.5]), vec![0.5, 0.5, -0.5, -0.5]);
        assert_eq!(Layout::unknown(2).to_stereo(&[1.0, 2.0, 3.0, 4.0]), vec![1.0, 2.0, 3.0, 4.0]);
        assert!(Layout::unknown(0).to_stereo(&[]).is_empty());
    }
}
