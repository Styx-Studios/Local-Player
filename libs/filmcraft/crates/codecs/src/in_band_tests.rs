//! // fork local-player-rs: Matroska files with no `CodecPrivate`, made here bit by bit.

use std::io::Cursor;
use std::sync::Arc;

use filmcraft_bitstream::{BitWriter, escape_rbsp};
use filmcraft_frame::PixelData;
use filmcraft_isobmff::CodecConfig;
use filmcraft_matroska::{MkvWriter, MuxOptions, TrackKind, TrackSpec};
use filmcraft_media::{FrameRequest, MediaError, MediaSource};
use filmcraft_time::Tick;

use super::*;
use crate::hw::NalStreamInfo;
use crate::stream_color_tests::{h264_sps, hevc_sps};

fn with_start_codes(nals: &[&[u8]]) -> Vec<u8> {
    nals.iter().flat_map(|nal| [&[0, 0, 0, 1][..], nal].concat()).collect()
}

fn with_lengths(nals: &[&[u8]]) -> Vec<u8> {
    nals.iter().flat_map(|nal| [&(nal.len() as u32).to_be_bytes()[..], nal].concat()).collect()
}

fn h264_pps() -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_ue(0); // pic_parameter_set_id
    w.write_ue(0); // seq_parameter_set_id
    w.write_bits(0, 2); // CAVLC, no field order
    w.write_ue(0); // slice groups
    w.write_ue(0);
    w.write_ue(0);
    w.write_bits(0, 3); // no weighted prediction
    w.write_se(0);
    w.write_se(0);
    w.write_se(0);
    w.write_bits(0b100, 3); // deblocking_filter_control_present_flag
    w.rbsp_trailing();
    [vec![0x68], escape_rbsp(&w.finish())].concat()
}

/// An IDR picture of one macroblock, all of it `luma`, with no compression (I_PCM).
fn h264_idr(n: u32, luma: u8) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_ue(0); // first_mb_in_slice
    w.write_ue(7); // slice_type: I
    w.write_ue(0); // pic_parameter_set_id
    w.write_bits(0, 4); // frame_num
    w.write_ue(n % 2); // idr_pic_id
    w.write_bits(0, 2); // dec_ref_pic_marking
    w.write_se(0); // slice_qp_delta
    w.write_ue(0);
    w.write_se(0);
    w.write_se(0);
    w.write_ue(25); // mb_type: I_PCM
    w.align_zero();
    for k in 0..384 {
        w.write_bits(if k < 256 { luma.into() } else { 128 }, 8);
    }
    w.rbsp_trailing();
    [vec![0x65], escape_rbsp(&w.finish())].concat()
}

fn film(codec: &str, private: &[u8], samples: &[Vec<u8>]) -> crate::MkvSource {
    let mut spec = TrackSpec::new(TrackKind::Video, codec);
    spec.codec_private = private.to_vec();
    spec.video_size = Some((16, 16));
    spec.default_duration_ns = Some(40_000_000);
    let mut w = MkvWriter::new(Cursor::new(Vec::new()), vec![spec], MuxOptions::default()).expect("writer");
    for (n, sample) in samples.iter().enumerate() {
        w.write_frame(0, n as i64 * 40_000_000, true, sample, None).expect("frame");
    }
    let bytes: Arc<[u8]> = w.finish().expect("finish").into_inner().into();
    crate::MkvSource::open("clip.mkv", bytes).expect("open")
}

/// The luma of picture `n`, after checking that it is flat.
fn luma(film: &crate::MkvSource, n: i64) -> Result<u8, MediaError> {
    let frame = film.video_frame(FrameRequest::full(Tick::from_rational(n * 40 + 1, 1, 1000)))?;
    let PixelData::Yuv8 { planes, .. } = &frame.data else { panic!("8 bits") };
    let first = planes[0][0];
    assert!(planes[0].iter().all(|y| *y == first));
    Ok(first)
}

const LUMAS: [u8; 4] = [40, 90, 140, 190];

/// What Chrome records: the parameter sets before the first picture, and nowhere else.
#[test]
fn h264_without_codec_private_plays() {
    let (sps, pps) = (h264_sps(1, 1, None), h264_pps());
    let pictures: Vec<Vec<u8>> = LUMAS.iter().zip(0..).map(|(y, n)| h264_idr(n, *y)).collect();
    let mut samples: Vec<Vec<u8>> = pictures.iter().map(|p| with_start_codes(&[p])).collect();
    samples[0] = with_start_codes(&[&sps, &pps, &pictures[0]]);
    let in_stream = film("V_MPEG4/ISO/AVC", &[], &samples);
    // Parameter sets with start codes in `CodecPrivate`, where a record belongs.
    let bare: Vec<Vec<u8>> = pictures.iter().map(|p| with_start_codes(&[p])).collect();
    let in_private = film("V_MPEG4/ISO/AVC", &with_start_codes(&[&sps, &pps]), &bare);
    // The same film as it should have been.
    let record = AvcConfig::new(vec![sps], vec![pps], 4).to_bytes();
    let prefixed: Vec<Vec<u8>> = pictures.iter().map(|p| with_lengths(&[p])).collect();
    let usual = film("V_MPEG4/ISO/AVC", &record, &prefixed);
    for (name, film) in [("in the stream", in_stream), ("in CodecPrivate", in_private), ("usual", usual)] {
        assert_eq!(film.info().video.as_ref().expect("video").codec, "H.264");
        // The last one first: a seek needs the sets as much as the start does.
        for n in [3, 0, 1, 2] {
            assert_eq!(luma(&film, n as i64).unwrap_or_else(|e| panic!("{name}, picture {n}: {e}")), LUMAS[n]);
        }
    }
}

/// Nothing to make a decoder from: refused, with the reason.
#[test]
fn a_stream_with_no_parameter_sets_is_refused() {
    let picture = h264_idr(0, 40);
    let (sps, pps) = (h264_sps(1, 1, None), h264_pps());
    for sample in [with_start_codes(&[&picture]), with_start_codes(&[&sps, &picture]), with_lengths(&[&sps, &pps, &picture]), vec![0, 0, 1], vec![9]]
    {
        let film = film("V_MPEG4/ISO/AVC", &[], &[sample.clone()]);
        assert!(matches!(luma(&film, 0), Err(MediaError::Unsupported(_))), "{sample:?}");
    }
}

/// The record made from an HEVC stream is the one its SPS describes, and the hardware decoder takes it.
#[test]
fn hevc_gets_its_record() {
    let (vps, sps, pps) = (vec![32 << 1, 1, 0x0C], hevc_sps(64, 48, None), vec![34 << 1, 1, 0xC0]);
    let samples = [with_start_codes(&[&vps, &sps]), with_start_codes(&[&pps, &[19 << 1, 1, 0x80]])];
    let entry = InBand::Hevc.entry(&[], |k| samples.get(k).cloned(), 64, 48).expect("an entry");
    let CodecConfig::Hevc(config) = entry.codec else { panic!("HEVC") };
    assert_eq!((config.general_profile_idc, config.general_level_idc, config.general_profile_compatibility_flags), (2, 123, 0x2000_0000));
    assert_eq!(config.general_constraint_indicator_flags, 0b1001 << 44);
    assert_eq!((config.chroma_format_idc, config.bit_depth_luma, config.bit_depth_chroma, config.num_temporal_layers), (1, 10, 10, 1));
    assert_eq!(config.arrays.iter().map(|a| a.nalus.clone()).collect::<Vec<_>>(), [vec![vps], vec![sps], vec![pps]]);
    let bytes = config.to_bytes();
    assert_eq!(HevcConfig::parse(&bytes).expect("a record"), config);
    assert!(NalStreamInfo::from_hvcc(&bytes).is_ok());
    // A damaged SPS makes no record.
    assert!(InBand::Hevc.entry(&[], |_| Some(with_start_codes(&[&[64, 1, 1], &[66, 1, 1], &[68, 1, 1]])), 64, 48).is_none());
}

#[test]
fn start_codes_become_lengths() {
    let both = [&[0, 0, 0, 1, 0x67, 1, 2][..], &[0, 0, 1, 0x68, 3], &[0, 0, 0, 1, 0x65, 0, 0, 3, 1]].concat();
    assert_eq!(length_prefixed(both), with_lengths(&[&[0x67, 1, 2], &[0x68, 3], &[0x65, 0, 0, 3, 1]]));
    let prefixed = with_lengths(&[&[0x65, 7, 8]]);
    assert_eq!(length_prefixed(prefixed.clone()), prefixed);
    assert_eq!(length_prefixed(Vec::new()), Vec::<u8>::new());
}
