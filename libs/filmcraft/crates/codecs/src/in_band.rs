//! // fork local-player-rs: H.264 and HEVC whose parameter sets come only in the stream (the Matroska
//! that Chrome records has no `CodecPrivate`, and its blocks are Annex B, with start codes).
//!
//! The configuration record the container should have had is made from the first samples, and each
//! sample is turned into the length-prefixed form that goes with it: the software and the hardware
//! decoders, and the colour of the stream, then work as with any other file.

use filmcraft_bitstream::{annexb_nals, unescape_rbsp};
use filmcraft_isobmff::{AvcConfig, HevcConfig, HevcNalArray, SampleEntry};

/// How many samples are looked at for the parameter sets.
const LOOK_AT: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InBand {
    Avc,
    Hevc,
}

impl InBand {
    /// The parameter sets of the codec, by NAL unit type, in the order of its configuration record.
    fn kinds(self) -> &'static [u8] {
        match self {
            Self::Avc => &[7, 8],
            Self::Hevc => &[32, 33, 34],
        }
    }

    fn kind(self, nal: &[u8]) -> Option<u8> {
        let first = *nal.first()?;
        Some(match self {
            Self::Avc => first & 0x1F,
            Self::Hevc => (first >> 1) & 0x3F,
        })
    }

    /// The sample entry of a stream whose first samples `read` gives. `None` when they are not Annex B,
    /// or have no parameter sets.
    pub(crate) fn entry(self, private: &[u8], read: impl Fn(usize) -> Option<Vec<u8>>, w: u16, h: u16) -> Option<SampleEntry> {
        let first = read(0)?;
        if !is_annexb(&first) {
            return None;
        }
        let kinds = self.kinds();
        let mut sets: Vec<Vec<Vec<u8>>> = vec![Vec::new(); kinds.len()];
        let mut look = |data: &[u8]| {
            for nal in annexb_nals(data) {
                let Some(slot) = kinds.iter().position(|k| Some(*k) == self.kind(nal)) else { continue };
                // A record counts them in 5 bits, and their bytes in 16.
                if nal.len() <= usize::from(u16::MAX) && sets[slot].len() < 31 && !sets[slot].iter().any(|s| s == nal) {
                    sets[slot].push(nal.to_vec());
                }
            }
            sets.iter().all(|s| !s.is_empty())
        };
        let found = (is_annexb(private) && look(private)) || look(&first) || (1..LOOK_AT).map_while(&read).any(|sample| look(&sample));
        if !found {
            return None;
        }
        match self {
            Self::Avc => {
                let pps = sets.pop()?;
                Some(SampleEntry::avc(AvcConfig::new(sets.pop()?, pps, 4), w, h))
            }
            Self::Hevc => Some(SampleEntry::hevc(hevc_config(sets)?, w, h)),
        }
    }
}

/// The record of ISO/IEC 14496-15 §8.3.3 from the VPS, SPS and PPS, in this order.
fn hevc_config(sets: Vec<Vec<Vec<u8>>>) -> Option<HevcConfig> {
    // After the two bytes of the NAL header: one byte of ids, then profile_tier_level (H.265 §7.3.3).
    let raw = unescape_rbsp(sets.get(1)?.first()?.get(2..)?);
    let sps = filmcraft_hevc::params::Sps::parse(&raw).ok()?;
    let ptl: [u8; 13] = raw.get(..13)?.try_into().ok()?;
    Some(HevcConfig {
        general_profile_space: ptl[1] >> 6,
        general_tier_flag: ptl[1] & 0x20 != 0,
        general_profile_idc: ptl[1] & 0x1F,
        general_profile_compatibility_flags: u32::from_be_bytes([ptl[2], ptl[3], ptl[4], ptl[5]]),
        general_constraint_indicator_flags: ptl[6..12].iter().fold(0, |all, b| all << 8 | u64::from(*b)),
        general_level_idc: ptl[12],
        chroma_format_idc: u8::try_from(sps.chroma_format_idc).ok()?,
        bit_depth_luma: u8::try_from(sps.bit_depth_luma).ok()?,
        bit_depth_chroma: u8::try_from(sps.bit_depth_chroma).ok()?,
        num_temporal_layers: ((ptl[0] >> 1) & 7) + 1,
        temporal_id_nested: ptl[0] & 1 != 0,
        length_size: 4,
        arrays: [32, 33, 34].into_iter().zip(sets).map(|(nal_type, nalus)| HevcNalArray { completeness: false, nal_type, nalus }).collect(),
        ..Default::default()
    })
}

/// Starts with a start code. No configuration record does: its first byte is the version, 1.
pub(crate) fn is_annexb(data: &[u8]) -> bool {
    data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1])
}

/// An Annex B sample with a length of 4 bytes before each NAL unit. A sample without start codes stays
/// as it is.
pub(crate) fn length_prefixed(sample: Vec<u8>) -> Vec<u8> {
    if !is_annexb(&sample) {
        return sample;
    }
    let mut out = Vec::with_capacity(sample.len() + 16);
    for nal in annexb_nals(&sample) {
        // One that does not fit in the length cannot be written, and no real sample is that long.
        let Ok(len) = u32::try_from(nal.len()) else { continue };
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(nal);
    }
    out
}

#[cfg(test)]
#[path = "in_band_tests.rs"]
mod tests;
