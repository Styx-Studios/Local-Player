//! Decodificação de arquivos de áudio.
//!
//! Dois backends, escolhidos pelo conteúdo:
//!
//! - **symphonia** (`mp3`, `mp2`, `flac`, `wav`, `aiff`, `m4a`/mp4 AAC/ALAC,
//!   `ogg`/`oga` Vorbis): probe com `Hint` pela extensão, faixa default,
//!   decode loop por pacote. Pacote corrompido é pulado; stream corrompido
//!   demais vira erro (a UI mostra e segue pra próxima).
//! - **filmcraft** (Ogg com `OpusHead`): o symphonia 0.5 não tem
//!   decodificador Opus; o `OggSource` do snapshot vendored tem (clean-room,
//!   RFC 6716/7845) e entrega PCM planar por acesso aleatório — seek de graça.
//!
//! O PCM sai **entrelaçado f32** na taxa da fonte, com a ordem dos canais que o
//! decodificador entrega ([`Layout`]); quem converte para a taxa do device e para
//! stereo é o motor.

use std::io::{BufReader, Read, Seek, SeekFrom};

use filmcraft_codecs::{OggSource, mp4};
use filmcraft_media::MediaSource;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CODEC_TYPE_AAC, CODEC_TYPE_MP1, CODEC_TYPE_MP2, CODEC_TYPE_MP3, CodecParameters, Decoder, DecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;

use super::channels::Layout;
use super::error::EngineError;
use super::file::MediaFile;
use super::formats::extension;

/// Um pedaço de PCM decodificado (entrelaçado, na taxa da fonte).
pub(super) struct Chunk {
    pub rate: u32,
    /// Which speaker each interleaved channel is.
    pub layout: Layout,
    pub samples: Vec<f32>,
}

/// Resultado de um seek. A fonte **sempre** fica numa posição tocável.
pub(super) struct Seeked {
    /// Posição efetiva (pode diferir do pedido: fim clampado ou retorno).
    pub position: f64,
    /// Falha não-fatal: alvo recusado e a fonte restaurada em `position`.
    pub warning: Option<String>,
}

/// Why there is no more sound, when it is not that the track ended.
#[derive(Debug)]
pub(super) enum NoSound {
    /// The player has no decoder for it.
    Unsupported(String),
    /// What is left can't be read or decoded.
    Broken(String),
}

impl From<String> for NoSound {
    fn from(why: String) -> Self {
        Self::Broken(why)
    }
}

impl std::fmt::Display for NoSound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::Unsupported(why) | Self::Broken(why)) = self;
        f.write_str(why)
    }
}

/// Backend de decodificação de uma faixa.
pub(super) trait AudioSource {
    /// Próximo pedaço de PCM; `None` = fim da faixa.
    fn next_chunk(&mut self) -> Result<Option<Chunk>, NoSound>;
    /// Reposiciona em `secs`. Se o alvo falhar, a fonte volta ao último ponto
    /// bom (ou ao começo) e o aviso vem em [`Seeked::warning`] — uma busca
    /// recusada nunca deixa o leitor no fim do arquivo.
    fn seek(&mut self, secs: f64) -> Seeked;
    /// Duração declarada pelo container, se houver.
    fn duration(&self) -> Option<f64>;
    fn sample_rate(&self) -> u32;
    /// What it decodes, by name.
    fn codec(&self) -> &str {
        ""
    }
    /// The length the file declares, when it is exact: a sound that ends well before it is a file cut short.
    fn declared(&self) -> Option<f64> {
        None
    }
}

/// Abre `path` no backend adequado.
pub(super) fn open(path: &str, file: &MediaFile) -> Result<Box<dyn AudioSource>, EngineError> {
    let head = file.head(4096).map_err(|e| EngineError::Open(e.to_string()))?;
    let opus = head.starts_with(b"OggS") && head.windows(8).any(|w| w == b"OpusHead");
    if opus {
        Ok(Box::new(OggOpusSource::open(path, file).map_err(EngineError::Open)?))
    } else {
        Ok(Box::new(SymphoniaSource::open(file, &extension(path))?))
    }
}

/// Why symphonia did not open a file.
fn refused(e: SymphoniaError) -> EngineError {
    match e {
        SymphoniaError::Unsupported(_) => EngineError::Unsupported(e.to_string()),
        _ => EngineError::Open(e.to_string()),
    }
}

// ── symphonia ────────────────────────────────────────────────────────────

struct SymphoniaSource {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    rate: u32,
    codec: &'static str,
    duration: Option<f64>,
    /// `duration` is what the file declares, and exact.
    exact: bool,
    /// Seconds in one unit of the packets' timestamps.
    tick: f64,
    /// Timestamp do último pacote decodificado (o ponto para onde voltar se um
    /// seek falhar).
    last_pos: f64,
}

impl SymphoniaSource {
    fn open(file: &MediaFile, ext: &str) -> Result<Self, EngineError> {
        let stream = MediaSourceStream::new(Box::new(file.stream()), Default::default());
        let mut hint = Hint::new();
        hint.with_extension(ext);
        // Gapless só no MP3 (atraso/padding declarados pelo LAME/Xing); os
        // outros formatos têm o timing no container e são tratados pelo
        // próprio demuxer. Um Xing/Info com contagem ZERADA (o que um ffmpeg
        // escrevendo em pipe/corte deixa) faz o symphonia calcular
        // `0 - delay - padding` e estourar: nesse caso o gapless fica de fora.
        let head = file.head(12).map_err(|e| EngineError::Open(e.to_string()))?;
        let mpeg = ext == "mp3" || head.starts_with(b"ID3") || MpegFrame::parse(&head).is_some();
        let tagged = if mpeg { mp3_frames_declared(file) } else { None };
        let gapless = mpeg && tagged != Some(0);
        let opts = FormatOptions { enable_gapless: gapless, ..FormatOptions::default() };
        let probed = symphonia::default::get_probe().format(&hint, stream, &opts, &MetadataOptions::default()).map_err(refused)?;
        let format = probed.format;
        // Primeira faixa que declara taxa de amostragem é a faixa de áudio: o
        // "default track" de um mp4 é o vídeo, e a fase 2 toca só o áudio.
        // (`or_else(default_track)` cobre containers onde o reader ainda não
        // preencheu os params — aí o erro "unknown sample rate" é honesto.)
        let track = format
            .tracks()
            .iter()
            .find(|t| t.codec_params.sample_rate.is_some())
            .or_else(|| format.default_track())
            .ok_or_else(|| EngineError::Open("no audio track".into()))?;
        let track_id = track.id;
        let params = track.codec_params.clone();
        let rate = params.sample_rate.ok_or_else(|| EngineError::Open("unknown sample rate".into()))?;
        let mpeg = matches!(params.codec, CODEC_TYPE_MP1 | CODEC_TYPE_MP2 | CODEC_TYPE_MP3);
        let tick = tick(&params, rate);
        let declared = params.n_frames.map(|n| n as f64 * tick);
        // A WAV written to a pipe: whoever wrote it never knew the size, and left the largest there is.
        let endless = (head.starts_with(b"RIFF")).then(|| endless_wav(&params, file.len())).flatten();
        let declared = endless.or(declared);
        // Without the count of a Xing/Info header the demuxer estimates the length of an MP3 from its first frames, and
        // that of a bare AAC stream always.
        let exact = if mpeg { tagged.is_some_and(|frames| frames > 0) } else { params.codec != CODEC_TYPE_AAC || mp4::sniff(&head) };
        let declared_ok = declared.is_some_and(|d| plausible_duration(d, file.len()));
        // Duração não confiável em MPEG de áudio: conta os cabeçalhos de frame
        // (barato e sem decode). É o que salva o MP3 cortado, cujo Xing declara
        // zero frames — sem isso a barra de seek vira ~4·10^14 s e qualquer
        // arrasto pra frente vira um seek para o infinito. Os outros formatos
        // mantêm a duração do container (não têm o defeito do Xing).
        let duration = if mpeg { if declared_ok { declared } else { scan_mpeg_audio_duration(file) } } else { declared };
        let decoder = symphonia::default::get_codecs().make(&params, &DecoderOptions::default()).map_err(refused)?;
        let codec = symphonia::default::get_codecs().get_codec(params.codec).map_or("", |codec| codec.short_name);
        Ok(Self { format, decoder, track_id, rate, codec, duration, exact, tick, last_pos: 0.0 })
    }

    /// Alvo efetivo: finito, ≥ 0 e com folga do fim conhecido (pedir a
    /// duração exata cai no EOF do último frame em MP3).
    fn clamp_target(&self, secs: f64) -> f64 {
        let secs = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
        match self.duration {
            Some(d) if d > 0.0 => secs.min((d - 0.1).max(0.0)),
            _ => secs,
        }
    }

    fn try_seek(&mut self, secs: f64) -> Result<f64, String> {
        let to = SeekTo::Time { time: Time::from(secs), track_id: Some(self.track_id) };
        self.format.seek(SeekMode::Accurate, to).map_err(|e| e.to_string())?;
        self.decoder.reset();
        self.last_pos = secs;
        Ok(secs)
    }
}

impl AudioSource for SymphoniaSource {
    fn next_chunk(&mut self) -> Result<Option<Chunk>, NoSound> {
        let mut misses = 0u32;
        loop {
            let packet = match self.format.next_packet() {
                Ok(p) => p,
                Err(SymphoniaError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
                Err(SymphoniaError::DecodeError(_)) => {
                    misses += 1;
                    if misses > 64 {
                        return Err(NoSound::Broken("danificado demais para continuar".into()));
                    }
                    continue;
                }
                Err(SymphoniaError::ResetRequired) => return Err(NoSound::Broken("stream pediu reset (codec mudou no meio)".into())),
                Err(e) => return Err(NoSound::Broken(e.to_string())),
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            let packet_ts = packet.ts();
            match self.decoder.decode(&packet) {
                Ok(buf) => {
                    let spec = *buf.spec();
                    let frames = buf.capacity();
                    if frames == 0 {
                        continue;
                    }
                    let mut sb = SampleBuffer::<f32>::new(frames as u64, spec);
                    sb.copy_interleaved_ref(buf);
                    let samples = sb.samples().to_vec();
                    self.rate = spec.rate;
                    // Ponto de retorno se um seek futuro for recusado.
                    self.last_pos = packet_ts as f64 * self.tick;
                    return Ok(Some(Chunk { rate: spec.rate, layout: Layout::from_symphonia(spec.channels), samples }));
                }
                Err(SymphoniaError::DecodeError(_)) => {
                    misses += 1;
                    if misses > 64 {
                        return Err(NoSound::Broken("pacotes corrompidos demais".into()));
                    }
                    continue;
                }
                Err(e) => return Err(NoSound::Broken(e.to_string())),
            }
        }
    }

    fn seek(&mut self, secs: f64) -> Seeked {
        let target = self.clamp_target(secs);
        match self.try_seek(target) {
            Ok(at) => Seeked { position: at, warning: None },
            Err(detail) => {
                // O alvo passou do último frame: o demuxer varreu até o EOF.
                // Volta para o último pacote decodificado — a faixa continua.
                let restore = if self.last_pos.is_finite() && self.last_pos > 0.0 { self.last_pos } else { 0.0 };
                match self.try_seek(restore) {
                    Ok(at) => Seeked { position: at, warning: Some(detail) },
                    Err(_) => match self.try_seek(0.0) {
                        Ok(at) => Seeked { position: at, warning: Some(detail) },
                        Err(again) => Seeked { position: 0.0, warning: Some(format!("{detail}; restaurar também falhou: {again}")) },
                    },
                }
            }
        }
    }

    fn duration(&self) -> Option<f64> {
        self.duration
    }

    fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn codec(&self) -> &str {
        self.codec
    }

    fn declared(&self) -> Option<f64> {
        self.duration.filter(|_| self.exact)
    }
}

/// Seconds in one unit of the lengths and times of a track. In an M4A it is the container's, and not always one sample of
/// what is heard: that of an HE-AAC is of the core, at half the rate.
fn tick(params: &CodecParameters, rate: u32) -> f64 {
    match params.time_base {
        Some(base) if base.numer > 0 && base.denom > 0 => f64::from(base.numer) / f64::from(base.denom),
        _ => 1.0 / f64::from(rate.max(1)),
    }
}

/// The least of the sizes that a program writes when it doesn't know: the largest there is, with or without sign, less
/// some headers.
const NOBODY_KNOWS: u64 = 0x7FFF_0000;

/// The length of a WAV whose header says 2 or 4 GB because nobody knew: what the file has. `None` for any other.
fn endless_wav(params: &CodecParameters, file_len: u64) -> Option<f64> {
    let bits = params.bits_per_coded_sample.or(params.bits_per_sample)?;
    let frame = u64::from(bits.div_ceil(8)) * params.channels?.count() as u64;
    let said = params.n_frames?.checked_mul(frame)?;
    let rate = params.sample_rate.filter(|rate| *rate > 0)?;
    (said > file_len && said >= NOBODY_KNOWS).then(|| (file_len / frame) as f64 / f64::from(rate))
}

// ── Ogg Opus (filmcraft) ─────────────────────────────────────────────────

struct OggOpusSource {
    src: OggSource,
    rate: u32,
    total: i64,
    pos: i64,
}

/// 100 ms por chamada a 48 kHz (tamanho de buffer confortável pro ring).
const OPUS_CHUNK_FRAMES: usize = 4_800;

impl OggOpusSource {
    fn open(path: &str, file: &MediaFile) -> Result<Self, String> {
        let src = OggSource::open_reader(path, file.reader()).map_err(|e| e.to_string())?;
        let info = src.info();
        let stream = info.audio_streams.first().ok_or_else(|| "no audio stream".to_string())?;
        let rate = if stream.sample_rate > 0 { stream.sample_rate } else { 48_000 };
        let total = info.duration.to_units_floor(i64::from(rate)).max(0);
        Ok(Self { src, rate, total, pos: 0 })
    }
}

impl AudioSource for OggOpusSource {
    fn next_chunk(&mut self) -> Result<Option<Chunk>, NoSound> {
        if self.pos >= self.total {
            return Ok(None);
        }
        let frames = (self.total - self.pos).min(OPUS_CHUNK_FRAMES as i64) as usize;
        let buf = self.src.audio(self.pos, frames, self.rate).map_err(|e| e.to_string())?;
        self.pos += frames as i64;
        let ch = buf.channels.len();
        let n = buf.frames();
        if ch == 0 || n == 0 {
            return Ok(None);
        }
        let mut samples = Vec::with_capacity(n * ch);
        for i in 0..n {
            for chan in &buf.channels {
                samples.push(chan.get(i).copied().unwrap_or(0.0));
            }
        }
        Ok(Some(Chunk { rate: self.rate, layout: Layout::from_filmcraft("Opus", ch), samples }))
    }

    fn seek(&mut self, secs: f64) -> Seeked {
        let s = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
        self.pos = ((s * f64::from(self.rate)) as i64).min(self.total);
        let position = if self.rate == 0 { 0.0 } else { self.pos as f64 / f64::from(self.rate) };
        Seeked { position, warning: None }
    }

    fn duration(&self) -> Option<f64> {
        if self.rate == 0 { None } else { Some(self.total as f64 / f64::from(self.rate)) }
    }

    fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn codec(&self) -> &str {
        "Opus"
    }
}

// ── MP3/MP2/MP1: duração quando o container mente ────────────────────────

/// Uma duração declarada só vale se couber nos bytes do arquivo. Um áudio real
/// nunca fica abaixo de 8 kbps; acima disso a conta `bytes·8/8000` é um teto
/// generoso (e pega o `n_frames` que estourou a subtração do gapless).
fn plausible_duration(secs: f64, file_len: u64) -> bool {
    if !secs.is_finite() || secs <= 0.0 {
        return false;
    }
    if file_len == 0 {
        return true;
    }
    let max = file_len as f64 * 8.0 / 8_000.0;
    secs <= max * 1.05 + 0.05
}

/// Cabeçalho MPEG de áudio (só o que o scan de duração usa).
#[derive(Clone, Copy)]
struct MpegFrame {
    /// 3 = MPEG-1, 2 = MPEG-2, 0 = MPEG-2.5 (1 é reservado).
    version: u8,
    /// 3 = Layer I, 2 = Layer II, 1 = Layer III (0 é reservado).
    layer: u8,
    sample_rate: u32,
    frame_size: usize,
    samples: u32,
    mono: bool,
}

const BR_MPEG1_L1: [u32; 15] = [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448];
const BR_MPEG1_L2: [u32; 15] = [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384];
const BR_MPEG1_L3: [u32; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
const BR_MPEG2_L1: [u32; 15] = [0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256];
const BR_MPEG2_L23: [u32; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
const SR_MPEG1: [u32; 3] = [44_100, 48_000, 32_000];
const SR_MPEG2: [u32; 3] = [22_050, 24_000, 16_000];
const SR_MPEG25: [u32; 3] = [11_025, 12_000, 8_000];

impl MpegFrame {
    fn parse(b: &[u8]) -> Option<Self> {
        if b.len() < 4 || b[0] != 0xFF || (b[1] & 0xE0) != 0xE0 {
            return None;
        }
        let version = (b[1] >> 3) & 0x03;
        let layer = (b[1] >> 1) & 0x03;
        if version == 1 || layer == 0 {
            return None;
        }
        let br_idx = usize::from((b[2] >> 4) & 0x0F);
        let sr_idx = usize::from((b[2] >> 2) & 0x03);
        if br_idx == 0 || br_idx == 15 || sr_idx == 3 {
            return None;
        }
        let padding = usize::from((b[2] >> 1) & 0x01);
        let mono = (b[3] >> 6) == 0x03;
        let mpeg1 = version == 3;
        let bitrates = match (mpeg1, layer) {
            (true, 3) => &BR_MPEG1_L1,
            (true, 2) => &BR_MPEG1_L2,
            (true, 1) => &BR_MPEG1_L3,
            (false, 3) => &BR_MPEG2_L1,
            _ => &BR_MPEG2_L23,
        };
        let bitrate = bitrates[br_idx].checked_mul(1_000)?;
        let sample_rate = match version {
            3 => SR_MPEG1[sr_idx],
            2 => SR_MPEG2[sr_idx],
            _ => SR_MPEG25[sr_idx],
        };
        if bitrate == 0 || sample_rate == 0 {
            return None;
        }
        let samples = match layer {
            3 => 384,
            2 => 1_152,
            _ if mpeg1 => 1_152,
            _ => 576,
        };
        // Layer I conta em slots de 4 bytes; Layer II/III em slots de 1 byte
        // (72 slots por frame no Layer III de MPEG-2/2.5).
        let coefficient = if layer == 3 {
            12u64
        } else if layer == 1 && !mpeg1 {
            72
        } else {
            144
        };
        let mut frame_size = (coefficient * u64::from(bitrate) / u64::from(sample_rate)) as usize;
        if layer == 3 {
            // Layer I: o padding é um slot de 4 bytes.
            frame_size = frame_size.saturating_add(padding).saturating_mul(4);
        } else {
            frame_size = frame_size.saturating_add(padding);
        }
        if frame_size < 4 {
            return None;
        }
        Some(Self { version, layer, sample_rate, frame_size, samples, mono })
    }

    /// Bytes de side info entre o header e um eventual Xing/Info/VBRI.
    fn side_info_len(&self) -> usize {
        if self.layer != 1 {
            return 0;
        }
        match (self.version == 3, self.mono) {
            (true, false) => 32,
            (true, true) => 17,
            (false, false) => 17,
            (false, true) => 9,
        }
    }
}

/// MPEG audio or AAC with no tag: a frame at the very start, and another right after it.
pub(super) fn starts_with_a_frame(head: &[u8]) -> bool {
    let adts = |at: usize| match head.get(at..at + 6) {
        Some(&[0xFF, b1, b2, b3, b4, b5]) if b1 & 0xF6 == 0xF0 && (b2 >> 2) & 0x0F < 13 => {
            Some(usize::from(b3 & 3) << 11 | usize::from(b4) << 3 | usize::from(b5 >> 5)).filter(|size| *size > 6)
        }
        _ => None,
    };
    let mpeg = |at: usize| head.get(at..).and_then(MpegFrame::parse).map(|frame| frame.frame_size);
    let twice = |size: &dyn Fn(usize) -> Option<usize>| size(0).is_some_and(|next| next >= head.len() || size(next).is_some());
    twice(&adts) || twice(&mpeg)
}

/// Primeiro frame MPEG válido do arquivo (offset + header), pulando ID3/capa.
fn find_first_mpeg_frame(file: &MediaFile) -> Option<(u64, MpegFrame)> {
    let mut file = file.stream();
    let mut buf = vec![0u8; 64 * 1024];
    let mut base = 0u64;
    let mut keep = 0usize;
    loop {
        let n = file.read(&mut buf[keep..]).ok()?;
        if n == 0 {
            return None;
        }
        let filled = keep + n;
        let mut i = 0;
        while i + 3 < filled {
            let Some(frame) = MpegFrame::parse(&buf[i..i + 4]) else {
                i += 1;
                continue;
            };
            // Um candidato só vale se o frame seguinte (quando já está no
            // buffer) também parece cabeçalho — filtro contra bytes de capa.
            let next = i + frame.frame_size;
            if next + 3 < filled && MpegFrame::parse(&buf[next..next + 4]).is_none() {
                i += 1;
                continue;
            }
            return Some((base + i as u64, frame));
        }
        keep = filled.min(3);
        buf.copy_within(filled - keep..filled, 0);
        base += (filled - keep) as u64;
    }
}

/// Quantos frames o Xing/Info declara, se houver. Com 0, o gapless do symphonia
/// subtrai delay/padding desse número e estoura (4,18·10^14 s no release,
/// panic no debug). Sem gapless, `n_frames` fica 0 e a duração do scan vale.
fn mp3_frames_declared(file: &MediaFile) -> Option<u32> {
    let (offset, frame) = find_first_mpeg_frame(file)?;
    if frame.layer != 1 {
        return None;
    }
    let mut file = file.stream();
    file.seek(SeekFrom::Start(offset + 4 + frame.side_info_len() as u64)).ok()?;
    let mut tag = [0u8; 8];
    file.read_exact(&mut tag).ok()?;
    let flags = u32::from_be_bytes([tag[4], tag[5], tag[6], tag[7]]);
    if !matches!(&tag[..4], b"Xing" | b"Info") || flags & 0x1 == 0 {
        return None;
    }
    let mut frames = [0u8; 4];
    file.read_exact(&mut frames).ok()?;
    Some(u32::from_be_bytes(frames))
}

/// Duração de MPEG de áudio pela contagem de cabeçalhos de frame (sem decode).
fn scan_mpeg_audio_duration(file: &MediaFile) -> Option<f64> {
    let (start, _) = find_first_mpeg_frame(file)?;
    let mut file = file.stream();
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut seconds = 0.0f64;
    let mut frames = 0u64;
    loop {
        let mut header = [0u8; 4];
        if reader.read_exact(&mut header).is_err() {
            break;
        }
        let Some(frame) = MpegFrame::parse(&header) else { break };
        let skip = match frame.frame_size.checked_sub(4) {
            Some(skip) => skip,
            None => break,
        };
        if skip > 0 && reader.seek_relative(skip as i64).is_err() {
            break;
        }
        seconds += f64::from(frame.samples) / f64::from(frame.sample_rate);
        frames += 1;
        if frames >= 5_000_000 {
            break;
        }
    }
    (frames > 0 && seconds.is_finite() && seconds > 0.0).then_some(seconds)
}

#[cfg(test)]
pub(super) mod tests {
    use std::path::Path;

    use super::super::file::Wanted;
    use super::*;

    /// WAV PCM 16 bits mono 8 kHz com 4 amostras (0, +0,5, -0,5, 0).
    pub(in crate::engine) fn wav_pcm16() -> Vec<u8> {
        let samples: [i16; 4] = [0, 16_384, -16_384, 0];
        let data_len = (samples.len() * 2) as u32;
        let mut v = Vec::with_capacity(44 + data_len as usize);
        v.extend_from_slice(b"RIFF");
        v.extend_from_slice(&(36 + data_len).to_le_bytes());
        v.extend_from_slice(b"WAVEfmt ");
        v.extend_from_slice(&16u32.to_le_bytes());
        v.extend_from_slice(&1u16.to_le_bytes()); // PCM
        v.extend_from_slice(&1u16.to_le_bytes()); // mono
        v.extend_from_slice(&8_000u32.to_le_bytes());
        v.extend_from_slice(&16_000u32.to_le_bytes()); // bytes/s
        v.extend_from_slice(&2u16.to_le_bytes()); // block align
        v.extend_from_slice(&16u16.to_le_bytes());
        v.extend_from_slice(b"data");
        v.extend_from_slice(&data_len.to_le_bytes());
        for s in samples {
            v.extend_from_slice(&s.to_le_bytes());
        }
        v
    }

    /// Decodifica a faixa inteira (taxa declarada, canais, samples, duração).
    fn decode_all(path: &str) -> Result<(u32, usize, Vec<f32>, Option<f64>), String> {
        let mut src = open(path, &file(path)).map_err(|e| e.to_string())?;
        let rate = src.sample_rate();
        let duration = src.duration();
        let mut channels = 0;
        let mut samples = Vec::new();
        while let Some(chunk) = src.next_chunk().map_err(|e| e.to_string())? {
            channels = chunk.layout.count();
            samples.extend(chunk.samples);
        }
        Ok((rate, channels, samples, duration))
    }

    fn file(path: &str) -> MediaFile {
        MediaFile::open(Path::new(path), Wanted::default()).expect("the test's file")
    }

    /// Exercita o caminho real probe → default audio track → decode loop com
    /// um arquivo pequeno: pega quebra de fiação no symphonia (extensão,
    /// params, conversão PCM) sem depender de cpal.
    #[test]
    fn wav_pcm16_decodifica_pelo_symphonia() {
        let path = temp_media("wav", &wav_pcm16());
        let decoded = decode_all(path.to_str().unwrap_or_default());

        assert!(decoded.is_ok(), "WAV de teste não decodificou: {:?}", decoded.as_ref().err());
        let Ok((rate, channels, samples, duration)) = decoded else { return };
        assert_eq!(rate, 8_000, "taxa declarada");
        assert_eq!(channels, 1, "canais");
        assert!(duration.is_none_or(|d| (d - 0.0005).abs() < 1e-9), "duração: {duration:?}");
        assert_eq!(samples.len(), 4);
        assert!((samples[1] - 0.5).abs() < 1e-3, "{samples:?}");
        assert!((samples[2] + 0.5).abs() < 1e-3, "{samples:?}");
    }

    /// The same for a file of sound alone, whose mask says which channel is the centre.
    #[test]
    fn the_centre_of_a_file_of_sound_is_heard_on_both_sides() {
        let frames = 64u32;
        let mut wav = b"RIFF".to_vec();
        wav.extend((60 + frames * 12).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(40u32.to_le_bytes());
        // WAVE_FORMAT_EXTENSIBLE, 5.1: the mask has the six first speakers.
        for word in [0xFFFEu16, 6] {
            wav.extend(word.to_le_bytes());
        }
        wav.extend(48_000u32.to_le_bytes());
        wav.extend((48_000u32 * 12).to_le_bytes());
        for word in [12u16, 16, 22, 16] {
            wav.extend(word.to_le_bytes());
        }
        wav.extend(0x3Fu32.to_le_bytes());
        wav.extend([1, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71]);
        wav.extend(b"data");
        wav.extend((frames * 12).to_le_bytes());
        for _ in 0..frames {
            for sample in [0i16, 0, 16_384, 0, 0, 0] {
                wav.extend(sample.to_le_bytes());
            }
        }
        let path = temp_media("wav", &wav).display().to_string();
        let chunk = open(&path, &file(&path)).expect("a WAV").next_chunk().expect("it decodes").expect("a chunk");
        let stereo = chunk.layout.to_stereo(&chunk.samples);
        assert!(!stereo.is_empty() && stereo.iter().all(|sample| *sample > 0.1), "{:?}", stereo.first());
    }

    /// Grava `bytes` num arquivo temporário com a extensão dada, numa pasta só dele.
    fn temp_media(ext: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = crate::scratch::folder("media").join(format!("media.{ext}"));
        std::fs::write(&path, bytes).expect("gravar arquivo de teste");
        path
    }

    /// Frame MPEG-1 Layer III 128 kbps/44,1 kHz estéreo (417 bytes). O payload
    /// de zeros decodifica como silêncio; com `tag`, carrega um Xing com a
    /// contagem ZERADA + LAME — exatamente o que um ffmpeg escrevendo em pipe
    /// deixa num corte, e a origem do `n_frames - delay` que estoura.
    fn mp3_frame(tag: bool) -> Vec<u8> {
        let mut frame = vec![0u8; 417];
        frame[0..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
        if tag {
            frame[36..40].copy_from_slice(b"Xing");
            frame[40..44].copy_from_slice(&0x0000_000F_u32.to_be_bytes());
            // frames/bytes/TOC/quality continuam zerados (o defeito).
            frame[156..165].copy_from_slice(b"Lavc62.28");
        }
        frame
    }

    fn mp3_sintetico(audio_frames: usize) -> Vec<u8> {
        let mut bytes = mp3_frame(true);
        for _ in 0..audio_frames {
            bytes.extend_from_slice(&mp3_frame(false));
        }
        bytes
    }

    /// Regressão do bug do João: MP3 "cortado" com Xing zerado declarava
    /// 4,18·10^14 s (o gapless subtraía delay de 0 frames). A duração tem que
    /// vir do scan de cabeçalhos, não do container.
    #[test]
    fn mp3_com_xing_zerado_nao_vira_duracao_absurda() {
        let path = temp_media("mp3", &mp3_sintetico(40));
        let Some(path_str) = path.to_str() else { return };
        assert_eq!(mp3_frames_declared(&file(path_str)), Some(0), "Xing com 0 frames não pode ligar o gapless");
        let opened = SymphoniaSource::open(&file(path_str), "mp3");
        let duration = match &opened {
            Ok(src) => src.duration(),
            Err(_) => None,
        };
        let open_error = opened.err();

        assert!(duration.is_some(), "MP3 sintético abriu sem duração: {open_error:?}");
        let Some(duration) = duration else { return };
        // 41 frames (Xing + 40 de áudio) × 1152 amostras a 44,1 kHz.
        let expected = 41.0 * 1152.0 / 44_100.0;
        assert!((duration - expected).abs() < 1e-6, "duração {duration} != {expected}");
        assert!(duration < 10.0, "duração absurda sobreviveu: {duration}");
    }

    /// A WAV of `frames` frames whose header says it has `said` bytes.
    fn wav_that_says(said: u32, frames: usize) -> Vec<u8> {
        let mut wav = wav_pcm16();
        wav.truncate(40);
        wav[4..8].copy_from_slice(&said.saturating_add(36).to_le_bytes());
        wav.extend_from_slice(&said.to_le_bytes());
        wav.resize(44 + frames * 2, 0);
        wav
    }

    /// The length says whether the file was cut short; a header that never knew it doesn't.
    #[test]
    fn only_a_length_that_is_known_is_declared() {
        let declared = |ext: &str, bytes: &[u8]| {
            let path = temp_media(ext, bytes);
            let source = open(&path.display().to_string(), &file(&path.display().to_string())).expect("it opens");
            (source.declared(), source.duration())
        };
        // 10 s in the header, 1 s in the file.
        assert_eq!(declared("wav", &wav_that_says(160_000, 8_000)), (Some(10.0), Some(10.0)));
        for said in [u32::MAX, 0x7FFF_FFFF, 0x7FFF_FFFF - 36, 0x7FFF_F000] {
            let (_, length) = declared("wav", &wav_that_says(said, 16_000));
            assert!(length.is_some_and(|secs| (secs - 2.0).abs() < 0.01), "written to a pipe, {said:#x}: {length:?}");
        }
        let (exact, length) = declared("mp3", &mp3_sintetico(80));
        assert!(exact.is_none() && length.is_some(), "counted here, not declared: {exact:?} {length:?}");
    }

    /// An HE-AAC in an M4A was half as long as it is: the container counts at the rate of the core, 24 kHz for 48.
    #[test]
    fn a_length_is_in_the_units_of_the_container() {
        let mut params = CodecParameters::new();
        params.with_sample_rate(48_000).with_n_frames(240_000);
        assert!((240_000.0 * tick(&params, 48_000) - 5.0).abs() < 1e-9);
        params.with_time_base(symphonia::core::units::TimeBase::new(1, 24_000));
        assert!((240_000.0 * tick(&params, 48_000) - 10.0).abs() < 1e-9);
    }

    /// An MP3 called `.wav`, and a WAV called `.mp3`.
    #[test]
    fn the_name_of_the_file_does_not_matter() {
        for (ext, bytes, codec) in [("wav", mp3_sintetico(40), "mp3"), ("ogg", mp3_sintetico(40), "mp3"), ("mp3", wav_pcm16(), "pcm_s16le")] {
            let path = temp_media(ext, &bytes).display().to_string();
            let mut source = open(&path, &file(&path)).unwrap_or_else(|e| panic!("{codec} as {ext}: {e}"));
            assert_eq!(source.codec(), codec);
            assert!(source.duration().is_some_and(|secs| secs < 10.0), "{:?}", source.duration());
            assert!(matches!(source.next_chunk(), Ok(Some(_))));
        }
    }

    /// Um seek para além do fim (a barra com duração quebrada pedia isso)
    /// recusa o alvo, volta para o último ponto decodificado e — crucial — o
    /// próximo pacote continua vindo (EOF aqui virava `TrackEnded` e pulava a
    /// faixa).
    #[test]
    fn seek_alem_do_fim_restaura_e_a_faixa_continua() {
        let path = temp_media("mp3", &mp3_sintetico(80));
        let Some(path_str) = path.to_str() else { return };
        let opened = SymphoniaSource::open(&file(path_str), "mp3");
        assert!(opened.is_ok(), "MP3 sintético não abriu: {:?}", opened.err());
        let Ok(mut src) = opened else {
            return;
        };
        let first_ok = matches!(src.next_chunk(), Ok(Some(_)));
        assert!(first_ok, "o frame silencioso precisa decodificar");

        // Sem duração conhecida o clamp não mascara o alvo fora do arquivo.
        src.duration = None;
        let outcome = AudioSource::seek(&mut src, 1.0e9);
        let continues = matches!(src.next_chunk(), Ok(Some(_)));

        assert!(outcome.warning.is_some(), "seek fora do arquivo tinha que avisar");
        assert!(outcome.position < 10.0, "posição restaurada absurda: {}", outcome.position);
        assert!(continues, "o decoder ficou no EOF: a UI trataria como fim de faixa e pularia");
    }

    /// Seek normal dentro da faixa continua funcionando (e o alvo é clampado
    /// com folga do fim para não cair no EOF do último frame).
    #[test]
    fn seek_dentro_da_faixa_e_clamp_do_fim() {
        let path = temp_media("mp3", &mp3_sintetico(80));
        let Some(path_str) = path.to_str() else { return };
        let opened = SymphoniaSource::open(&file(path_str), "mp3");
        assert!(opened.is_ok(), "MP3 sintético não abriu: {:?}", opened.err());
        let Ok(mut src) = opened else {
            return;
        };
        let inside = AudioSource::seek(&mut src, 1.0);
        let near_end = AudioSource::seek(&mut src, 1.0e9);
        let duration = src.duration();
        let after_ok = matches!(src.next_chunk(), Ok(Some(_)));

        assert!(inside.warning.is_none(), "seek de 1 s recusado: {:?}", inside.warning);
        assert!((inside.position - 1.0).abs() < 1e-9, "posição {}", inside.position);
        assert!(near_end.warning.is_none(), "seek para o fim recusado: {:?}", near_end.warning);
        if let Some(d) = duration {
            assert!((near_end.position - (d - 0.1).max(0.0)).abs() < 1e-9, "clamp do fim: {}", near_end.position);
        }
        assert!(after_ok, "decoder parou no seek do fim");
    }

    /// O WAV (PCM) continua abrindo e aceitando seek pelo mesmo trait.
    #[test]
    fn wav_aceita_seek() {
        let path = temp_media("wav", &wav_pcm16());
        let Some(path_str) = path.to_str() else { return };
        let opened = SymphoniaSource::open(&file(path_str), "wav");
        assert!(opened.is_ok(), "WAV de teste não abriu: {:?}", opened.err());
        let Ok(mut src) = opened else {
            return;
        };
        let outcome = AudioSource::seek(&mut src, 0.0);
        let chunk_ok = matches!(src.next_chunk(), Ok(Some(_)));
        assert!(outcome.warning.is_none(), "seek do WAV: {:?}", outcome.warning);
        assert_eq!(outcome.position, 0.0);
        assert!(chunk_ok, "WAV não decodificou depois do seek");
    }
}
