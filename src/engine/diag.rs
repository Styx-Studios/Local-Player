//! Diagnóstico de um arquivo sem abrir janela: `--probe` e `--bench`.
//!
//! Os dois passam pelo **mesmo caminho de abertura** do player
//! ([`super::video::open_media`], o hub do FilmCraft), para que o resultado
//! valha para o que a UI faz. `--bench` é decode puro: sem áudio, sem GPU, sem
//! egui — é o que separa "o decode não acompanha o tempo real" (H1) de "a UI
//! engargala no upload/repaint" (H3).
//!
//! Nenhum dos dois é caminho de produto: são ferramentas de diagnóstico
//! permanentes (o João roda `--bench` no MKV que travou e manda a saída).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::Instant;

use filmcraft_codecs::hw::HwStats;
use filmcraft_frame::PixelData;
use filmcraft_media::{FrameRequest, SharedSource};
use filmcraft_time::Tick;

use super::decoder;
use super::error::EngineError;
use super::file::{MediaFile, Wanted};
use super::formats::{self, Reader};
use super::video::{self, VideoInfo};
use crate::metrics;

/// Metadados de uma faixa de vídeo.
#[derive(Clone, Debug)]
pub struct ProbeVideo {
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub pixel_format: String,
    pub bitrate: Option<u64>,
    pub has_alpha: bool,
}

/// Metadados de uma faixa de áudio.
#[derive(Clone, Debug)]
pub struct ProbeAudio {
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u32,
    pub bits_per_sample: Option<u32>,
    /// Language, title and flags as the player lists the track (A key).
    pub track: super::AudioTrackInfo,
}

/// Metadados de uma faixa de legenda embutida no container.
#[derive(Clone, Debug)]
pub struct ProbeSubtitle {
    pub language: String,
    pub codec: String,
    pub name: String,
    /// O player interpreta as amostras deste codec.
    pub supported: bool,
}

/// O que o `--probe` imprime.
#[derive(Clone, Debug)]
pub struct ProbeReport {
    pub path: String,
    pub container: String,
    pub duration: f64,
    pub file_size: Option<u64>,
    /// bits/s (declarado pelo container ou estimado por arquivo/duração).
    pub bitrate: Option<u64>,
    pub video: Option<ProbeVideo>,
    pub audio: Vec<ProbeAudio>,
    /// Faixas de legenda embutidas (idioma, codec, nome).
    pub subtitles: Vec<ProbeSubtitle>,
    /// Hardware decoding para este stream: "provável (…)" ou "não (motivo)".
    pub hwdec: String,
}

/// Lê os metadados de `path`, pelo mesmo leitor que o player usaria. Decodifica no máximo o primeiro quadro, ou o
/// primeiro pedaço do som.
pub fn probe(path: &str) -> Result<ProbeReport, EngineError> {
    let file = video::open_file(path, Wanted::default())?;
    formats::open(path, &file, |reader| match reader {
        Reader::Container => probe_container(path, &file),
        Reader::Sound => probe_sound(path, &file),
    })
}

/// A file of sound alone: what the first piece of it says, as no container says more.
fn probe_sound(path: &str, file: &MediaFile) -> Result<ProbeReport, EngineError> {
    let mut source = decoder::open(path, file)?;
    let first =
        source.next_chunk().map_err(|why| EngineError::Open(why.to_string()))?.ok_or_else(|| EngineError::Open(format!("{path}: no sound")))?;
    let duration = source.duration().unwrap_or(0.0);
    let channels = first.layout.count() as u32;
    let track = super::AudioTrackInfo {
        language: String::new(),
        title: String::new(),
        codec: source.codec().to_owned(),
        channels,
        default: false,
        forced: false,
    };
    Ok(ProbeReport {
        path: path.to_string(),
        container: formats::extension(path),
        duration,
        file_size: Some(file.len()),
        bitrate: metrics::estimate_bitrate(Some(file.len()), duration),
        video: None,
        audio: vec![ProbeAudio { codec: track.codec.clone(), sample_rate: first.rate, channels, bits_per_sample: None, track }],
        subtitles: Vec::new(),
        hwdec: "n/a (sem vídeo)".into(),
    })
}

/// The label of the first picture, for a container that doesn't say how many bits its video has (Matroska, AVI, MPEG).
fn decoded_format(source: &SharedSource) -> String {
    match catch_unwind(AssertUnwindSafe(|| source.video_frame(FrameRequest::full(Tick::ZERO)))) {
        Ok(Ok(frame)) => match &frame.data {
            PixelData::Yuv8 { chroma, .. } => format!("YUV {} 8-bit", chroma.label()),
            PixelData::Yuv16 { chroma, bits, .. } => format!("YUV {} {bits}-bit", chroma.label()),
            PixelData::Rgba8(_) | PixelData::RgbaF32(_) => "RGBA".into(),
        },
        // `--bench` tells why.
        Ok(Err(_)) | Err(_) => String::new(),
    }
}

fn probe_container(path: &str, file: &MediaFile) -> Result<ProbeReport, EngineError> {
    let source = video::open_media(path, file)?;
    let info = source.info();
    let duration = info.duration.seconds();
    let bitrate = info.video.as_ref().and_then(|v| v.bitrate).or_else(|| metrics::estimate_bitrate(info.file_size, duration));
    let video = info.video.as_ref().map(|v| ProbeVideo {
        codec: v.codec.clone(),
        width: v.width,
        height: v.height,
        fps: v.frame_rate.sane().as_f64(),
        pixel_format: if v.pixel_format.is_empty() { decoded_format(&source) } else { v.pixel_format.clone() },
        bitrate: v.bitrate,
        has_alpha: v.has_alpha,
    });
    let audio = info
        .audio_streams
        .iter()
        .zip(super::audio_tracks::from_media(info))
        .map(|(a, track)| ProbeAudio {
            codec: a.codec.clone(),
            sample_rate: a.sample_rate,
            channels: a.channels,
            bits_per_sample: a.bits_per_sample,
            track,
        })
        .collect();
    let hwdec = match video.as_ref() {
        Some(v) => crate::system::hardware_decoding(&v.codec, v.width, v.height, &v.pixel_format),
        None => "n/a (sem vídeo)".into(),
    };
    // Legendas embutidas: um chip próprio (o hub não as põe no MediaInfo).
    let subtitles = match video::subtitle_tracks(file) {
        Ok(tracks) => tracks
            .into_iter()
            .map(|t| ProbeSubtitle { language: t.language, codec: t.codec.name().to_owned(), name: t.name, supported: t.codec.is_supported() })
            .collect(),
        Err(e) => {
            say!("probe: legendas: {e}");
            Vec::new()
        }
    };
    Ok(ProbeReport {
        path: path.to_string(),
        container: info.container.clone(),
        duration,
        file_size: info.file_size,
        bitrate,
        video,
        audio,
        subtitles,
        hwdec,
    })
}

/// Um trecho de 10 s de tempo de mídia no benchmark (revela "estabilizou
/// porque o conteúdo ficou mais fácil" vs. melhoria real).
#[derive(Clone, Debug)]
pub struct BenchBucket {
    pub media_start: f64,
    pub frames: usize,
    pub fps: f64,
}

/// O que o `--bench` imprime.
#[derive(Clone, Debug)]
pub struct BenchReport {
    pub path: String,
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub frames: usize,
    /// Segundos de mídia decodificados.
    pub media_secs: f64,
    pub wall_secs: f64,
    pub decode_fps: f64,
    pub mean_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
    pub buckets: Vec<BenchBucket>,
    /// Contadores do cache do fork no intervalo do bench.
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub seeks: u64,
    pub evicted: u64,
    /// Tempo médio dentro dos decoders por sample (ms).
    pub decoder_ms_per_sample: f64,
    pub cache_mb: f64,
    pub rss_mb: f64,
    pub rss_peak_mb: f64,
    /// Política em vigor: "on (Media Foundation)" / "off".
    pub hwdec: String,
    /// Decoder que realmente decodificou o trecho (MF vs SW), pelos contadores do hub.
    pub decoder: String,
}

/// What `--bench` says of a track of sound: that it decodes, and that it is not silence.
#[derive(Clone, Debug)]
pub struct BenchSound {
    pub codec: String,
    pub channels: usize,
    pub secs: f64,
    pub peak: f32,
    pub error: Option<String>,
}

/// Decodes up to [`SOUND_SECS`] of each track of sound of `path`.
pub fn bench_sound(path: &str, seconds: Option<f64>) -> Result<Vec<BenchSound>, EngineError> {
    const SOUND_SECS: f64 = 10.0;
    const RATE: u32 = 48_000;
    let limit = seconds.unwrap_or(SOUND_SECS).min(SOUND_SECS);
    let file = video::open_file(path, Wanted::default())?;
    formats::open(path, &file, |reader| match reader {
        Reader::Sound => {
            let mut source = decoder::open(path, &file)?;
            Ok(vec![listen(source.codec().to_owned(), source.as_mut(), limit)])
        }
        Reader::Container => {
            let source = video::open_media(path, &file)?;
            let info = source.info();
            let tracks = info.audio_streams.iter().enumerate();
            Ok(tracks
                .map(|(n, stream)| match video::MediaAudio::open(source.clone(), n, RATE, info.duration.seconds()) {
                    Ok(mut sound) => listen(stream.codec.clone(), sound.as_mut(), limit),
                    Err(e) => BenchSound {
                        codec: stream.codec.clone(),
                        channels: stream.channels as usize,
                        secs: 0.0,
                        peak: 0.0,
                        error: Some(e.to_string()),
                    },
                })
                .collect())
        }
    })
}

fn listen(codec: String, source: &mut dyn decoder::AudioSource, limit: f64) -> BenchSound {
    let mut heard = BenchSound { codec, channels: 0, secs: 0.0, peak: 0.0, error: None };
    while heard.secs < limit {
        match catch_unwind(AssertUnwindSafe(|| source.next_chunk())) {
            Ok(Ok(Some(chunk))) => {
                heard.channels = chunk.layout.count();
                heard.secs += (chunk.samples.len() / heard.channels.max(1)) as f64 / f64::from(chunk.rate.max(1));
                heard.peak = chunk.samples.iter().fold(heard.peak, |peak, sample| peak.max(sample.abs()));
            }
            Ok(Ok(None)) => break,
            Ok(Err(why)) => {
                heard.error = Some(why.to_string());
                break;
            }
            Err(_) => {
                heard.error = Some("decoder panicked".into());
                break;
            }
        }
    }
    heard
}

/// Decodifica `seconds` segundos (ou a faixa inteira, se `None`) o mais rápido
/// possível e mede o decode por frame. `None`: a file with no picture.
pub fn bench(path: &str, seconds: Option<f64>) -> Result<Option<BenchReport>, EngineError> {
    let file = video::open_file(path, Wanted::default())?;
    formats::open(path, &file, |reader| match reader {
        Reader::Container => bench_video(path, &file, seconds),
        Reader::Sound => decoder::open(path, &file).map(|_| None),
    })
}

fn bench_video(path: &str, file: &MediaFile, seconds: Option<f64>) -> Result<Option<BenchReport>, EngineError> {
    let source = video::open_media(path, file)?;
    let info = source.info();
    let Some(vinfo) = VideoInfo::from_media(info) else { return Ok(None) };
    if !(vinfo.fps.is_finite() && vinfo.fps > 0.0) {
        return Err(EngineError::Open(format!("{path}: frame rate invalido ({})", vinfo.fps)));
    }
    let duration = (info.duration.seconds() > 0.0).then(|| info.duration.seconds());
    let media_limit = match (seconds, duration) {
        (Some(s), _) if s.is_finite() && s > 0.0 => s,
        (_, Some(d)) => d,
        // Sem duração e sem --seconds: um trecho limitado (não decodifica para sempre).
        _ => 60.0,
    };
    let frames = ((media_limit * vinfo.fps).ceil() as usize).max(1);
    let step = 1.0 / vinfo.fps;
    let repeat_limit = (5.0 / step).ceil().max(1.0) as usize;

    let before = filmcraft_codecs::gop_stats();
    let before_hw = filmcraft_codecs::hw::hw_stats();
    let started = Instant::now();
    let mut samples_us: Vec<u32> = Vec::with_capacity(frames.min(200_000));
    let mut buckets: Vec<BenchBucket> = Vec::new();
    let mut bucket_start = started;
    let mut bucket_frames = 0usize;
    let mut bucket_idx = 0usize;
    let mut repeats = 0usize;
    let mut last: Option<Arc<filmcraft_frame::VideoFrame>> = None;
    let mut decoded = 0usize;
    let mut last_t = 0.0;

    for i in 0..frames {
        let t = i as f64 * step;
        last_t = t;
        let idx = (t / 10.0) as usize;
        if idx != bucket_idx {
            // Fecha o trecho anterior com o tempo de parede gasto nele.
            if bucket_frames > 0 {
                let bucket_wall = bucket_start.elapsed().as_secs_f64().max(1e-6);
                buckets.push(BenchBucket { media_start: bucket_idx as f64 * 10.0, frames: bucket_frames, fps: bucket_frames as f64 / bucket_wall });
            }
            bucket_idx = idx;
            bucket_start = Instant::now();
            bucket_frames = 0;
        }

        let t0 = Instant::now();
        let frame = source.video_frame(FrameRequest::full(Tick::from_seconds_f64(t))).map_err(|e| EngineError::Decode(format!("{path}: {e}")))?;
        let us = t0.elapsed().as_micros().min(u128::from(u32::MAX)) as u32;
        samples_us.push(us);
        decoded += 1;
        bucket_frames += 1;

        let same = last.as_ref().is_some_and(|l| Arc::ptr_eq(l, &frame));
        if same {
            repeats += 1;
            if repeats >= repeat_limit {
                // Fim sem duração declarada: o source repete o último frame.
                drop(frame);
                break;
            }
        } else {
            repeats = 0;
        }
        last = Some(frame);
    }

    let wall = started.elapsed().as_secs_f64();
    if bucket_frames > 0 {
        let bucket_wall = bucket_start.elapsed().as_secs_f64().max(1e-6);
        buckets.push(BenchBucket { media_start: bucket_idx as f64 * 10.0, frames: bucket_frames, fps: bucket_frames as f64 / bucket_wall });
    }
    let after = filmcraft_codecs::gop_stats();
    let delta = after - before;
    let hw = metrics::hw_delta(before_hw, filmcraft_codecs::hw::hw_stats());
    let codec_label = info.video.as_ref().map_or("", |v| v.codec.as_str());
    let (rss_mb, rss_peak_mb) = metrics::rss_mb();

    let mean = if samples_us.is_empty() { 0.0 } else { samples_us.iter().map(|v| f64::from(*v)).sum::<f64>() / samples_us.len() as f64 / 1e3 };
    let mut sorted = samples_us;
    sorted.sort_unstable();
    let p95 = percentile(&sorted, 0.95);
    let max = sorted.last().map_or(0.0, |v| f64::from(*v) / 1e3);

    Ok(Some(BenchReport {
        path: path.to_string(),
        codec: info.video.as_ref().map(|v| v.codec.clone()).unwrap_or_default(),
        width: vinfo.width,
        height: vinfo.height,
        fps: vinfo.fps,
        frames: decoded,
        media_secs: last_t + step,
        wall_secs: wall,
        decode_fps: if wall > 0.0 { decoded as f64 / wall } else { 0.0 },
        mean_ms: mean,
        p95_ms: p95,
        max_ms: max,
        buckets,
        cache_hits: delta.hits,
        cache_misses: delta.misses,
        seeks: delta.seeks,
        evicted: delta.evicted,
        decoder_ms_per_sample: delta.decode_ms_per_sample(),
        cache_mb: filmcraft_codecs::cached_bytes() as f64 / (1024.0 * 1024.0),
        rss_mb,
        rss_peak_mb,
        hwdec: hwdec_policy_label(),
        decoder: decoder_label(&hw, codec_label),
    }))
}

/// A política de hwdec em vigor para o `--bench`.
fn hwdec_policy_label() -> String {
    if !filmcraft_codecs::hw::hardware_decoding() {
        return "off".into();
    }
    match filmcraft_codecs::hw::hw_backend() {
        Some(backend) => format!("on ({backend})"),
        None => "on (no backend registered)".into(),
    }
}

/// Qual decoder decodificou o trecho, pelos contadores do hub: quadros de
/// hardware, recusas da factory e quedas no meio do stream.
fn decoder_label(hw: &HwStats, codec: &str) -> String {
    let backend = filmcraft_codecs::hw::hw_backend().unwrap_or("hardware");
    if !filmcraft_codecs::hw::hardware_decoding() {
        return "software (hardware decoding off)".into();
    }
    if hw.fallbacks > 0 {
        return format!("{backend} → software (fell back mid-stream)");
    }
    if hw.frames > 0 {
        return format!("{backend} (hardware)");
    }
    if hw.declined > 0 {
        return "software (the hardware decoder declined this stream)".into();
    }
    if !filmcraft_hwdec::codec::taken(codec) {
        return "software (no hardware path for this codec)".into();
    }
    "software".into()
}

/// p95 (ou outro quantil) de amostras em µs → ms.
fn percentile(sorted_us: &[u32], q: f64) -> f64 {
    if sorted_us.is_empty() {
        return 0.0;
    }
    let idx = ((sorted_us.len() - 1) as f64 * q.clamp(0.0, 1.0)).round() as usize;
    f64::from(sorted_us[idx.min(sorted_us.len() - 1)]) / 1e3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentil_do_bench() {
        let mut v: Vec<u32> = (1..=100).collect();
        v.sort_unstable();
        assert!((percentile(&v, 0.95) - 0.095).abs() < 1e-9);
        assert_eq!(percentile(&[], 0.95), 0.0);
    }

    #[test]
    fn probe_refuses_what_is_not_media() {
        let folder = crate::scratch::folder("probe");
        let notes = folder.join("notes.txt").display().to_string();
        assert!(probe(&notes).expect_err("no file").to_string().contains("notes.txt"));
        std::fs::write(&notes, "not a film").unwrap();
        assert!(matches!(probe(&notes), Err(EngineError::Unsupported(_))));
        assert!(matches!(bench(&notes, Some(1.0)), Err(EngineError::Unsupported(_))));
    }

    #[test]
    fn probe_reads_a_file_of_sound_alone() {
        let path = crate::scratch::folder("probe-sound").join("four.wav");
        std::fs::write(&path, decoder::tests::wav_pcm16()).unwrap();
        let report = probe(&path.display().to_string()).expect("a WAV");
        assert!(report.video.is_none());
        let [audio] = &report.audio[..] else { panic!("one track: {:?}", report.audio) };
        assert_eq!((audio.codec.as_str(), audio.sample_rate, audio.channels), ("pcm_s16le", 8_000, 1));
        assert_eq!(report.container, "wav");
    }

    #[test]
    fn bench_listens_to_the_sound() {
        let path = crate::scratch::folder("bench-sound").join("four.wav");
        std::fs::write(&path, decoder::tests::wav_pcm16()).unwrap();
        let path = path.display().to_string();
        assert!(matches!(bench(&path, Some(1.0)), Ok(None)), "it has no picture, and that is no error");
        let heard = bench_sound(&path, Some(1.0)).expect("a WAV");
        let [sound] = &heard[..] else { panic!("one track: {heard:?}") };
        assert_eq!((sound.codec.as_str(), sound.channels, sound.error.as_deref()), ("pcm_s16le", 1, None));
        assert!((sound.secs - 4.0 / 8000.0).abs() < 1e-9 && (sound.peak - 0.5).abs() < 1e-3, "{sound:?}");
    }

    /// The first picture of 10 bits is what says so when the container doesn't.
    #[test]
    fn the_bits_come_from_the_picture() {
        let path = crate::scratch::folder("probe-bits").join("ten.y4m");
        let mut film = b"YUV4MPEG2 W4 H4 F25:1 Ip A1:1 C420p10\nFRAME\n".to_vec();
        film.extend_from_slice(&[0; (16 + 4 + 4) * 2]);
        std::fs::write(&path, film).unwrap();
        let path = path.display().to_string();
        let source = video::open_media(&path, &video::open_file(&path, Wanted::default()).unwrap()).expect("a film");
        assert_eq!(decoded_format(&source), "YUV 4:2:0 10-bit");
    }

    #[test]
    fn bench_recusa_arquivo_inexistente() {
        assert!(bench("nao-existe.mkv", Some(1.0)).is_err());
    }
}
