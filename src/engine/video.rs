//! Pipeline de vídeo (fase 3): container → decode em thread própria → frames.
//!
//! - **Demux + decode** pelo hub do FilmCraft (`filmcraft-codecs`): MP4/MOV
//!   (H.264/HEVC), MKV/WebM (VP8/VP9/AV1/H.264) e o que mais o hub abrir. O
//!   mesmo `SharedSource` serve o áudio ([`MediaAudio`]) e o vídeo, então o
//!   arquivo é aberto uma vez só.
//! - **Thread própria** ("video-decode"): pede frames ao hub por PTS e os envia
//!   por um canal **síncrono de 4 posições** — a thread para quando a UI não
//!   consome (pausa) e o ring nunca acumula 1080p/4K em memória.
//! - **Atraso**: quando o decode não acompanha o som, a thread pede quadros mais
//!   à frente e deixa os vencidos para trás ([`super::catch_up`]); o som nunca espera.
//! - **Seek** é um comando com geração: frames de uma geração antiga são
//!   descartados pela UI. O hub acha o sync sample anterior (GOP-aware) sozinho.
//! - **Fim**: quando a posição passa da duração (ou o decoder devolve o mesmo
//!   frame por 5 s com duração desconhecida) a thread manda `End` e dorme.
//!
//! O áudio de arquivos de vídeo sai por aqui também: `MediaSource::audio`
//! decodifica AAC/MP3/Opus/AC-3/E-AC-3/FLAC/Vorbis/PCM com o próprio container,
//! já reamostrado para a taxa do device (o ring da fase 2 não muda).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError, sync_channel};
use std::time::{Duration, Instant};
use std::{fmt, path::Path};

use filmcraft_frame::{PixelData, VideoFrame};
use filmcraft_media::cancel::{with_cancel, with_catch_up};
use filmcraft_media::{FrameRequest, MediaError, SharedSource};
use filmcraft_time::Tick;

use crate::metrics::Metrics;
use crate::video::{Frame, Planes};

use super::Clock;
use super::catch_up::{Ask, CatchUp, Work};
use super::channels::Layout;
use super::decoder::{AudioSource, Chunk, NoSound, Seeked};
use super::error::{EngineError, ErrorKind};
use super::file::{MediaFile, Wanted};

/// Maior lado aceito no decode/render (igual ao limite do render).
pub const MAX_DIMENSION: u32 = crate::video::MAX_DIMENSION;
/// Frames que o decode pode adiantar antes de esperar a UI.
const RING: usize = 4;
/// 100 ms de áudio por chamada a 48 kHz (o ring da fase 2 reamostra/empacota).
const AUDIO_CHUNK_FRAMES: usize = 4_800;
/// Quantos frames repetidos (posição andando) contam como "acabou" quando o
/// container não declara duração: 5 s de vídeo.
const UNKNOWN_DURATION_REPEAT_SECS: f64 = 5.0;
/// Quanto de vídeo o decode pode decodificar **à frente** do relógio mestre.
///
/// Sem isso a thread decodifica o arquivo inteiro o mais rápido que o CPU
/// permite (o canal de 4 não segura nada: a UI drena tudo a cada repaint) e
/// empurra frames para o heap/cache sem relação com o playback — a fonte da
/// pressão de memória e da disputa de CPU com a UI (H1/H2/H3). 250 ms é folga
/// suficiente para o jitter do relógio de áudio e limita o heap.
const DECODE_LEAD_SECS: f64 = 0.25;
/// Passo de espera do pacing: curto o bastante para um seek/stop responder já.
const PACE_POLL: Duration = Duration::from_millis(20);

/// How much of the film the decoder may refuse in a row before the file is given up, once a picture was shown. After a
/// damaged stretch it starts again at a keyframe, which may take this long to come; the sound goes on meanwhile.
const REFUSED_SECS: f64 = 20.0;
/// The same for a film that has not shown a picture yet: its start may be damaged, or it may be all like that.
const REFUSED_AT_FIRST_SECS: f64 = 3.0;

/// Metadados do vídeo de um container, do jeito que a UI precisa.
#[derive(Clone, Copy, Debug)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    /// Quadros por segundo (nominal do container).
    pub fps: f64,
    pub duration: f64,
    /// Pixel aspect ratio (n, d); (0,0) = quadrado.
    pub par: (u32, u32),
    /// Pico de luminância sinalizado pelo container (`MaxCLL`/mastering
    /// display), em nits. `None` = o tonemap usa o env/default.
    pub hdr_peak_nits: Option<f32>,
}

impl VideoInfo {
    pub fn from_media(info: &filmcraft_media::MediaInfo) -> Option<Self> {
        let v = info.video.as_ref()?;
        Some(Self {
            width: v.width,
            height: v.height,
            fps: v.frame_rate.sane().as_f64(),
            duration: info.duration.seconds(),
            par: v.par,
            hdr_peak_nits: v.hdr.as_ref().and_then(|h| h.peak_nits()),
        })
    }
}

/// A file that no container reader takes is read whole for the formats that only open like that, up to this size: a
/// large file that is not media would fill the memory just to be refused.
const WHOLE_FILE: u64 = 64 * 1024 * 1024;

/// Abre um container pelo hub, lendo o arquivo sob demanda (índice agora,
/// samples quando pedidos — não carrega o arquivo inteiro na memória).
pub(super) fn open_media(path: &str, file: &MediaFile) -> Result<SharedSource, EngineError> {
    filmcraft_media::reader::open_reader_within(path, file.reader(), &filmcraft_codecs::reader_openers(), &filmcraft_codecs::openers(), WHOLE_FILE)
        .map_err(|e| match e {
            MediaError::Unsupported(_) => EngineError::Unsupported(e.to_string()),
            _ => EngineError::Open(e.to_string()),
        })
}

/// The file at `path`, to be read while it is `wanted`.
pub(super) fn open_file(path: &str, wanted: Wanted) -> Result<MediaFile, EngineError> {
    MediaFile::open(Path::new(path), wanted).map_err(|e| EngineError::Open(format!("{path}: {e}")))
}

/// Faixas de legenda embutidas do container (o `--probe` lista; a UI extrai as
/// cues por [`crate::subtitle`]). Só lê o índice/`Tracks`, nunca o payload.
pub(super) fn subtitle_tracks(file: &MediaFile) -> Result<Vec<filmcraft_codecs::subtitles::SubtitleTrack>, EngineError> {
    filmcraft_codecs::subtitles::probe(&file.reader()).map_err(|e| EngineError::Open(e.to_string()))
}

// ── áudio do container ───────────────────────────────────────────────────

/// Faixa de áudio do container via hub: janelas aleatórias na taxa do device.
pub(super) struct MediaAudio {
    source: SharedSource,
    /// Which of the container's audio streams this reads (`MediaInfo::audio_streams` index).
    stream: usize,
    rate: u32,
    /// Total de frames na taxa do device (`i64::MAX` quando a duração é desconhecida).
    total: i64,
    pos: i64,
}

impl MediaAudio {
    /// [`EngineError::UnsupportedSound`] when there is no decoder for the track: containers list it all the same.
    pub(super) fn open(source: SharedSource, stream: usize, rate: u32, duration: f64) -> Result<Box<dyn AudioSource>, EngineError> {
        if source.info().audio_streams.get(stream).is_none() {
            return Err(EngineError::Open("no audio track".into()));
        }
        if rate == 0 {
            return Err(EngineError::NoDevice("device sample rate is zero".into()));
        }
        // Enough for a track that starts a little after the picture: before its first packet there is only silence. One that
        // starts later still is found out when it gets there.
        if let Err(why @ MediaError::Unsupported(_)) = source.audio_stream(stream, 0, rate as usize, rate) {
            return Err(EngineError::UnsupportedSound(why.to_string()));
        }
        let total = if duration.is_finite() && duration > 0.0 { (duration * f64::from(rate)) as i64 } else { i64::MAX };
        Ok(Box::new(Self { source, stream, rate, total: total.max(1), pos: 0 }))
    }
}

impl AudioSource for MediaAudio {
    fn next_chunk(&mut self) -> Result<Option<Chunk>, NoSound> {
        if self.pos >= self.total {
            return Ok(None);
        }
        let frames = (self.total - self.pos).min(AUDIO_CHUNK_FRAMES as i64).max(0) as usize;
        if frames == 0 {
            return Ok(None);
        }
        let buf = self.source.audio_stream(self.stream, self.pos, frames, self.rate).map_err(|e| match e {
            MediaError::Unsupported(_) => NoSound::Unsupported(e.to_string()),
            _ => NoSound::Broken(e.to_string()),
        })?;
        self.pos += frames as i64;
        let channels = buf.channel_count();
        let n = buf.frames();
        if channels == 0 || n == 0 {
            return Ok(None);
        }
        // Planar → entrelaçado: o motor converte para stereo (`Layout::to_stereo`).
        let mut samples = Vec::with_capacity(n * channels);
        for i in 0..n {
            for ch in &buf.channels {
                samples.push(ch.get(i).copied().unwrap_or(0.0));
            }
        }
        let codec = self.source.info().audio_streams.get(self.stream).map_or("", |s| s.codec.as_str());
        Ok(Some(Chunk { rate: self.rate, layout: Layout::from_filmcraft(codec, channels), samples }))
    }

    fn seek(&mut self, secs: f64) -> Seeked {
        let s = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
        let frame = (s * f64::from(self.rate)).round();
        self.pos = (frame as i64).clamp(0, self.total);
        let position = if self.rate == 0 { 0.0 } else { self.pos as f64 / f64::from(self.rate) };
        Seeked { position, warning: None }
    }

    fn duration(&self) -> Option<f64> {
        (self.total != i64::MAX && self.rate > 0).then(|| self.total as f64 / f64::from(self.rate))
    }

    fn sample_rate(&self) -> u32 {
        self.rate
    }
}

// ── pipeline de vídeo ────────────────────────────────────────────────────

/// What the UI asks of the thread. A seek also cancels the picture being decoded (`VideoPipeline::cancel`).
enum VideoCmd {
    Seek {
        secs: f64,
        generation: u64,
    },
    /// Whether anyone sees the picture.
    Watched(bool),
    Stop,
}

/// Mensagem da thread de decode para a UI.
#[derive(Debug)]
pub enum VideoMsg {
    Frame {
        frame: Frame,
        generation: u64,
    },
    /// Chegou ao fim do vídeo (a UI avança a playlist quando não há áudio).
    End {
        generation: u64,
    },
    /// Falha de decode/seek: a UI mostra o erro e pula a faixa.
    Error {
        generation: u64,
        kind: ErrorKind,
        detail: String,
    },
}

/// Handle da UI para o pipeline de uma faixa.
pub struct VideoPipeline {
    pub info: VideoInfo,
    /// The sound of the file is heard, and its end is the end of the track. The engine changes it, when there is no sound
    /// output or when it turns out half way that nothing decodes it; then the end is that of the picture.
    pub(super) heard: Arc<AtomicBool>,
    /// The last picture was decoded.
    pub over: bool,
    /// Geração corrente de seek (mensagens de gerações antigas são velhas).
    pub generation: u64,
    cmd: Sender<VideoCmd>,
    /// Set after each command: the picture being decoded (a seek may have to decode seconds of film to get to its own)
    /// is given up, and the thread goes to the command.
    cancel: Arc<AtomicBool>,
    rx: Receiver<VideoMsg>,
}

impl fmt::Debug for VideoPipeline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VideoPipeline").field("info", &self.info).field("has_audio", &self.has_audio()).finish_non_exhaustive()
    }
}

impl VideoPipeline {
    /// One with no thread behind it: the test says what the decoder would, at the first generation.
    #[cfg(test)]
    pub fn scripted(info: VideoInfo, has_audio: bool) -> (Self, SyncSender<VideoMsg>) {
        let (cmd, _) = std::sync::mpsc::channel();
        let (tx, rx) = sync_channel(RING);
        (Self { info, heard: Arc::new(AtomicBool::new(has_audio)), over: false, generation: 0, cmd, cancel: Arc::default(), rx }, tx)
    }

    /// The sound of the file is heard: its end is the end of the track.
    pub fn has_audio(&self) -> bool {
        self.heard.load(Ordering::Acquire)
    }

    /// Seek: incrementa a geração, manda a thread reposicionar e descarta o que
    /// ainda estava no canal (frames velhos).
    pub fn seek(&mut self, secs: f64) {
        self.generation = self.generation.wrapping_add(1);
        self.over = false;
        self.send(VideoCmd::Seek { secs: if secs.is_finite() { secs.max(0.0) } else { 0.0 }, generation: self.generation });
        self.drain();
    }

    /// Whether anyone sees the picture. While nobody does (the window is minimized) nothing is decoded; once somebody does
    /// again, it starts from the picture at `now`.
    pub fn watch(&mut self, seen: bool, now: f64) {
        self.send(VideoCmd::Watched(seen));
        if seen {
            self.seek(now);
        } else {
            self.drain();
        }
    }

    fn send(&self, cmd: VideoCmd) {
        // The thread may have ended, with the last picture or an error.
        let _ = self.cmd.send(cmd);
        // In this order: the thread lowers the flag before it looks at the commands.
        self.cancel.store(true, Ordering::Release);
    }

    /// Próxima mensagem (não bloqueia).
    pub fn try_recv(&self) -> Option<VideoMsg> {
        self.rx.try_recv().ok()
    }

    /// Descarta o que está na fila — chamado no seek (o decode pode estar
    /// bloqueado no canal cheio e só vê o comando depois de liberar espaço).
    pub fn drain(&self) {
        while self.rx.try_recv().is_ok() {}
    }
}

impl Drop for VideoPipeline {
    fn drop(&mut self) {
        self.send(VideoCmd::Stop);
    }
}

/// Sobe a thread de decode de `source` e devolve o handle da UI.
///
/// `metrics` recebe os contadores de decode; `clock` é o relógio mestre: a
/// thread só decodifica até [`DECODE_LEAD_SECS`] à frente dele (pacing).
pub(super) fn spawn(
    source: &SharedSource,
    info: VideoInfo,
    has_audio: bool,
    start: f64,
    metrics: Arc<Metrics>,
    clock: Arc<Clock>,
) -> Result<VideoPipeline, EngineError> {
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
    let (frame_tx, frame_rx) = sync_channel(RING);
    let src = source.clone();
    let cancel = Arc::new(AtomicBool::new(false));
    let heard = Arc::new(AtomicBool::new(has_audio));
    let io = Iface { rx: cmd_rx, cancel: cancel.clone(), heard: heard.clone(), tx: frame_tx, name: source.info().name.clone(), metrics, clock };
    let spawned = std::thread::Builder::new().name("video-decode".into()).spawn(move || worker(src, info, start, io));
    match spawned {
        Ok(_) => Ok(VideoPipeline { info, heard, over: false, generation: 0, cmd: cmd_tx, cancel, rx: frame_rx }),
        Err(e) => Err(EngineError::Open(format!("video thread: {e}"))),
    }
}

struct Playback {
    generation: u64,
    pos: f64,
    /// `false` depois do `End` (só um Seek revive).
    live: bool,
    /// The first picture since the file opened or since a seek: the one at `pos`, however late it is.
    first: bool,
    last: Option<Arc<VideoFrame>>,
    /// Pedidos seguidos que devolveram o mesmo quadro.
    repeats: usize,
    catch_up: CatchUp,
    /// Where the pictures being refused start.
    refused_since: Option<f64>,
    /// Nobody sees the picture.
    unseen: bool,
}

impl Playback {
    fn at(pos: f64, generation: u64) -> Self {
        Self {
            generation,
            pos: pos.max(0.0),
            live: true,
            first: true,
            last: None,
            repeats: 0,
            catch_up: CatchUp::default(),
            refused_since: None,
            unseen: false,
        }
    }
}

fn apply(cmd: VideoCmd, state: &mut Playback) -> bool {
    match cmd {
        VideoCmd::Seek { secs, generation } => {
            *state = Playback { unseen: state.unseen, ..Playback::at(secs, generation) };
            false
        }
        VideoCmd::Watched(seen) => {
            state.unseen = !seen;
            false
        }
        VideoCmd::Stop => true,
    }
}

/// Drena os comandos pendentes; `true` = parar a thread.
fn drain_commands(rx: &Receiver<VideoCmd>, state: &mut Playback) -> bool {
    loop {
        match rx.try_recv() {
            Ok(cmd) => {
                if apply(cmd, state) {
                    return true;
                }
            }
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => return true,
        }
    }
}

/// Resultado do pacing de um frame.
enum Pace {
    /// Pode decodificar: o frame está dentro da janela do relógio.
    Ready,
    /// Um comando mexeu no estado (seek): reavaliar pos/geração no loop.
    Restart,
    /// A thread deve terminar (Stop ou UI fechou).
    Stop,
}

/// Segura a thread até o frame de `state.pos` estar a menos de [`DECODE_LEAD_SECS`] do
/// relógio mestre. Enquanto espera, os comandos (seek/stop) são atendidos.
fn pace(clock: &Clock, rx: &Receiver<VideoCmd>, state: &mut Playback) -> Pace {
    loop {
        let ahead = state.pos - clock.position();
        if !ahead.is_finite() || ahead <= DECODE_LEAD_SECS {
            return Pace::Ready;
        }
        let wait = Duration::from_secs_f64((ahead - DECODE_LEAD_SECS).clamp(0.005, PACE_POLL.as_secs_f64()));
        match rx.recv_timeout(wait) {
            Ok(cmd) => {
                // Um Seek muda a posição: voltar ao loop para reavaliar. Stop sai.
                return if apply(cmd, state) { Pace::Stop } else { Pace::Restart };
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Pace::Stop,
        }
    }
}

/// Canal da UI + instrumentação e relógio: o que o worker precisa além do
/// source e da faixa.
struct Iface {
    rx: Receiver<VideoCmd>,
    cancel: Arc<AtomicBool>,
    heard: Arc<AtomicBool>,
    tx: SyncSender<VideoMsg>,
    name: String,
    metrics: Arc<Metrics>,
    clock: Arc<Clock>,
}

/// It runs at the normal priority. The work of the decoders is done by the threads of their own pools, which are at that one
/// too: below it, this one would hold nothing back, and with the processor taken it would never get its turn.
fn worker(source: SharedSource, info: VideoInfo, start: f64, io: Iface) {
    let Iface { rx, cancel, heard, tx, name, metrics, clock } = io;
    let step = if info.fps.is_finite() && info.fps > 0.0 { 1.0 / info.fps } else { 1.0 / 30.0 };
    let repeat_limit = (UNKNOWN_DURATION_REPEAT_SECS / step).ceil().max(1.0) as usize;
    // The last picture starts a step before the end.
    let end = (info.duration > 0.0).then(|| (info.duration - step).max(0.0));
    let mut state = Playback::at(start, 0);
    let mut shown = false;

    loop {
        cancel.store(false, Ordering::Release);
        if drain_commands(&rx, &mut state) {
            return;
        }
        let has_audio = heard.load(Ordering::Acquire);
        // A film with no sound and no duration only ends when the pictures do: that one goes on.
        let asleep = state.unseen && (has_audio || info.duration > 0.0);
        if state.live && asleep && !has_audio && is_over(&info, clock.position()) {
            let _ = tx.send(VideoMsg::End { generation: state.generation });
            state.live = false;
        }
        if !state.live || asleep {
            // Fim do vídeo, ou ninguém olhando: dorme até um comando (nada de girar CPU).
            match rx.recv_timeout(Duration::from_millis(250)) {
                Ok(cmd) => {
                    if apply(cmd, &mut state) {
                        return;
                    }
                    continue;
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }

        // Pacing: nunca decodificar muito à frente do relógio mestre (memória e
        // CPU ficam proporcionais ao playback, não ao throughput do decoder).
        match pace(&clock, &rx, &mut state) {
            Pace::Ready => {}
            Pace::Restart => continue,
            Pace::Stop => return,
        }

        // The sound does not wait for the picture: one that is late makes up for it here (`catch_up`).
        let ask = if state.first {
            Ask::exactly(state.pos)
        } else {
            state.catch_up.next(state.pos, clock.position(), step, end, |after, until| {
                source.keyframe_between(Tick::from_seconds_f64(after), Tick::from_seconds_f64(until)).map(Tick::seconds)
            })
        };
        let late = (ask.skipped > 0).then_some(Tick::ZERO);
        let request = FrameRequest::full(Tick::from_seconds_f64(ask.at));
        let before = filmcraft_codecs::gop_stats();
        let started = Instant::now();
        let decoded = with_cancel(&cancel, || with_catch_up(late, || catch_unwind(AssertUnwindSafe(|| source.video_frame(request)))));
        // The command that cancelled it is waiting. The decoder is as it was, and the same picture may be asked for again.
        if matches!(decoded, Ok(Err(MediaError::Cancelled))) {
            continue;
        }
        let work = filmcraft_codecs::gop_stats() - before;
        state.catch_up.decoded(ask, Work { decoded: work.decoded, left_out: work.skipped }, started.elapsed());
        // Latência percebida do frame: pedido ao hub + planos prontos para a GPU.
        let decoded = decoded.map(|decoded| {
            decoded.map_err(|e| (is_final(&e), e.to_string())).and_then(|frame| {
                let same = state.last.as_ref().is_some_and(|last| Arc::ptr_eq(last, &frame));
                let planes = if same { None } else { Some(frame_planes(&frame, ask.at)?) };
                Ok((frame, planes))
            })
        });
        metrics.note_decoded(started.elapsed());
        let (frame, planes) = match decoded {
            Ok(Ok(decoded)) => decoded,
            // One picture refused does not end the film: the next ones are tried, for a while.
            Ok(Err((is_final, why))) => {
                let since = *state.refused_since.get_or_insert_with(|| {
                    say!("engine: vídeo: quadro em {:.3}s recusado: {why}", ask.at);
                    ask.at
                });
                let limit = if shown { REFUSED_SECS } else { REFUSED_AT_FIRST_SECS };
                if is_final || ask.at - since >= limit {
                    let kind = if is_final { ErrorKind::Unsupported } else { ErrorKind::Decode };
                    let _ = tx.send(VideoMsg::Error { generation: state.generation, kind, detail: format!("{name}: {why}") });
                    return;
                }
                metrics.note_dropped(ask.skipped as u64 + 1, ask.skipped as u64);
                state.pos = ask.at + step;
                if is_over(&info, state.pos) {
                    let _ = tx.send(VideoMsg::End { generation: state.generation });
                    state.live = false;
                }
                continue;
            }
            Err(_) => {
                // Panic de biblioteca (arquivo corrompido) não mata a UI: vira erro.
                let _ =
                    tx.send(VideoMsg::Error { generation: state.generation, kind: ErrorKind::Decode, detail: format!("{name}: decoder panicked") });
                return;
            }
        };
        state.first = false;
        state.refused_since = None;
        if ask.skipped > 0 {
            metrics.note_dropped(ask.skipped as u64, ask.skipped as u64);
        }
        match planes {
            None => state.repeats += 1,
            Some(planes) => {
                state.repeats = 0;
                state.last = Some(frame);
                shown = true;
                if tx.send(VideoMsg::Frame { frame: planes, generation: state.generation }).is_err() {
                    return; // UI fechou
                }
            }
        }

        state.pos = ask.at + step;
        if is_over(&info, state.pos) || state.repeats >= repeat_limit {
            let _ = tx.send(VideoMsg::End { generation: state.generation });
            state.live = false;
        }
    }
}

/// `pos` is past the last picture. With a microsecond of slack: the sum of the steps does not land on the duration
/// exactly.
fn is_over(info: &VideoInfo, pos: f64) -> bool {
    info.duration > 0.0 && pos >= info.duration - 1e-6
}

/// No other picture of the file would do better.
fn is_final(e: &MediaError) -> bool {
    matches!(e, MediaError::Unsupported(_) | MediaError::NoStream(_) | MediaError::Offline(_))
}

/// Extrai os planos do frame do hub: 8 bits vai direto (os buffers do cache são
/// compartilhados por `Arc`), 10–16 bits é convertido para amostra `R16Unorm` na
/// thread de decode (o único lugar que paga a cópia). RGBA não é suportado na
/// saída de vídeo da fase 3.
///
/// The error says whether every picture of the file would have it too.
fn frame_planes(frame: &VideoFrame, pts: f64) -> Result<Frame, (bool, String)> {
    let (width, height) = (frame.width, frame.height);
    let (chroma, bits, planes) = match &frame.data {
        PixelData::Yuv8 { planes, chroma, .. } => (*chroma, 8, Planes::U8(planes.clone())),
        PixelData::Yuv16 { planes, chroma, bits, .. } => {
            let plane = |n: usize| Arc::new(to_unorm16(&planes[n], *bits, frame.color.range));
            (*chroma, *bits, Planes::U16([plane(0), plane(1), plane(2)]))
        }
        PixelData::Rgba8(_) | PixelData::RgbaF32(_) => return Err((true, format!("unsupported pixel format ({width}×{height} RGBA)"))),
    };
    let (w, h) = crate::video::chroma_dims(width, height, chroma);
    let whole = |plane: usize, w: u32, h: u32| w > 0 && h > 0 && planes.samples(plane) >= w as usize * h as usize;
    if !(whole(0, width, height) && whole(1, w, h) && whole(2, w, h)) {
        return Err((false, format!("the decoded picture ({width}×{height}) is not whole")));
    }
    Ok(Frame { width, height, chroma, bits, planes, color: frame.color, pts })
}

/// `u16` de `bits` bits → amostra `R16Unorm` em bytes little-endian.
///
/// O shader usa a matriz de 8 bits ([`crate::video::color::yuv_to_rgb`]): a
/// amostra tem que valer `código de 8 bits / 255`. Na faixa limitada o código
/// de 10 bits `v` equivale ao de 8 bits `v/4` (preto 64, branco 940 — os dois
/// escalam por `2^(bits-8)`), então a amostra é `v / (255·2^(bits-8))`; na
/// faixa completa é `v / (2^bits − 1)`. É a mesma convenção do `normalize_y` /
/// `normalize_c` do `filmcraft_color`. Valores acima do branco nominal (super
/// white do HDR) saturam em 65535, como o clamp do shader faria.
fn to_unorm16(plane: &[u16], bits: u32, range: filmcraft_color::Range) -> Vec<u8> {
    let bits = bits.clamp(8, 16);
    let denom = match range {
        filmcraft_color::Range::Limited => 255.0 * (1u32 << (bits - 8)) as f32,
        filmcraft_color::Range::Full => ((1u32 << bits) - 1) as f32,
    };
    let scale = 65535.0 / denom;
    // The sums are done once for each code there is, and not for each sample: `round` alone is a call. What is over the
    // last code is as white as it is.
    let last = u16::MAX >> (16 - bits);
    let samples: Vec<[u8; 2]> = (0..=last).map(|v| ((f32::from(v) * scale).round().clamp(0.0, 65535.0) as u16).to_le_bytes()).collect();
    let mut out = vec![0; plane.len() * 2];
    for (sample, &v) in out.as_chunks_mut::<2>().0.iter_mut().zip(plane) {
        *sample = samples[usize::from(v.min(last))];
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use filmcraft_media::MediaSource;

    use super::*;

    /// Ler uma amostra little-endian do plano convertido e normalizar como a
    /// textura `R16Unorm` faz (0..1).
    fn sample(bytes: &[u8], i: usize) -> f32 {
        f32::from(u16::from_le_bytes([bytes[i * 2], bytes[i * 2 + 1]])) / 65535.0
    }

    /// 10 bits limitado → amostra na convenção do shader: preto 64 e branco 940
    /// da matriz de 8 bits, croma neutro em 512. E a matriz aplicada à amostra
    /// devolve branco/preto/neutro exatos — valida a convenção ponta a ponta.
    #[test]
    fn unorm16_limitado_bate_com_a_matriz() {
        let plane = [64u16, 940, 512, 1023];
        let out = to_unorm16(&plane, 10, filmcraft_color::Range::Limited);
        assert_eq!(out.len(), 8);
        // preto limitado 64 → 16/255; branco 940 → 235/255; neutro 512 → 128/255.
        assert!((sample(&out, 0) - 16.0 / 255.0).abs() < 1e-5);
        assert!((sample(&out, 1) - 235.0 / 255.0).abs() < 1e-5);
        assert!((sample(&out, 2) - 128.0 / 255.0).abs() < 1e-5);
        // super white (1023) satura em branco.
        assert_eq!(sample(&out, 3), 1.0);

        let m = crate::video::color::yuv_to_rgb(&filmcraft_color::ColorInfo {
            range: filmcraft_color::Range::Limited,
            ..filmcraft_color::ColorInfo::REC709
        });
        let white = m.apply_normalized(sample(&out, 1), sample(&out, 2), sample(&out, 2));
        let black = m.apply_normalized(sample(&out, 0), sample(&out, 2), sample(&out, 2));
        for (got, want) in white.iter().zip([1.0, 1.0, 1.0]) {
            assert!((got - want).abs() < 1e-4, "branco 10-bit: {white:?}");
        }
        for (got, want) in black.iter().zip([0.0, 0.0, 0.0]) {
            assert!((got - want).abs() < 1e-4, "preto 10-bit: {black:?}");
        }
    }

    /// 10 bits de faixa completa: código/1023 direto (0 → 0, 1023 → 1).
    #[test]
    fn unorm16_faixa_completa() {
        let out = to_unorm16(&[0, 512, 1023], 10, filmcraft_color::Range::Full);
        assert_eq!(sample(&out, 0), 0.0);
        assert!((sample(&out, 2) - 1.0).abs() < 1e-6);
        assert!((sample(&out, 1) - 512.0 / 1023.0).abs() < 1e-4);
        // 12 bits limitado: branco 235·16 = 3760 também cai em 235/255.
        let out = to_unorm16(&[64 * 16, 3760], 12, filmcraft_color::Range::Limited);
        assert!((sample(&out, 1) - 235.0 / 255.0).abs() < 1e-5);
    }

    /// 8 bits passa direto (não entra nesta função, mas o clamps/limites valem
    /// se um decodificador entregar Yuv16 de 8 bits).
    #[test]
    fn unorm16_de_8_bits() {
        let out = to_unorm16(&[0, 128, 255], 8, filmcraft_color::Range::Limited);
        for i in 0..3 {
            assert!((sample(&out, i) - [0.0f32, 128.0 / 255.0, 1.0][i]).abs() < 1e-5);
        }
    }

    /// Every value there is, at every depth and in both ranges, against the sum done for each sample.
    #[test]
    fn every_code_has_the_sample_of_its_own_sum() {
        let codes: Vec<u16> = (0..=u16::MAX).collect();
        for bits in 8..=16 {
            for range in [filmcraft_color::Range::Limited, filmcraft_color::Range::Full] {
                let white = match range {
                    filmcraft_color::Range::Limited => 255.0 * (1u32 << (bits - 8)) as f32,
                    filmcraft_color::Range::Full => ((1u32 << bits) - 1) as f32,
                };
                let out = to_unorm16(&codes, bits, range);
                assert_eq!(out.len(), codes.len() * 2);
                for (&code, sample) in codes.iter().zip(out.as_chunks().0) {
                    let sum = (f32::from(code) * (65535.0 / white)).round().clamp(0.0, 65535.0) as u16;
                    assert_eq!(u16::from_le_bytes(*sample), sum, "code {code} of {bits} bits, {range:?}");
                }
            }
        }
    }

    /// Gera um Y4M minúsculo (4:2:0) com `frames` quadros e grava no temp.
    fn y4m_no_temp(w: u32, h: u32, frames: usize, tag: &str) -> String {
        let planos = (w * h + 2 * ((w.div_ceil(2)) * (h.div_ceil(2)))) as usize;
        let mut file = format!("YUV4MPEG2 W{w} H{h} F25:1 Ip A1:1 C420\n").into_bytes();
        for i in 0..frames {
            file.extend_from_slice(b"FRAME\n");
            let mut frame = vec![(i * 16) as u8; planos];
            frame[0] = 255;
            file.extend_from_slice(&frame);
        }
        let path = crate::scratch::folder(tag).join("video.y4m");
        assert!(std::fs::write(&path, &file).is_ok(), "gravar Y4M de teste");
        path.to_string_lossy().to_string()
    }

    fn open_path(path: &str) -> Result<SharedSource, EngineError> {
        open_media(path, &open_file(path, Wanted::default())?)
    }

    /// Relógio mestre de teste na altura do lead máximo: nada de pacing, e nada atrasado para um arquivo de poucos quadros.
    fn free_clock() -> Arc<Clock> {
        let clock = Arc::new(Clock::default());
        clock.publish(0.1);
        clock
    }

    /// The speech of a 5.1 film is in the centre: it leaves the container with the layout that sends it to both sides.
    #[test]
    fn the_centre_of_a_film_is_heard_on_both_sides() {
        struct Speech(filmcraft_media::MediaInfo);
        impl filmcraft_media::MediaSource for Speech {
            fn info(&self) -> &filmcraft_media::MediaInfo {
                &self.0
            }
            fn video_frame(&self, _: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
                Err(MediaError::NoStream("video"))
            }
            fn audio(&self, _: i64, frames: usize, rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
                let mut sound = filmcraft_frame::AudioBuffer::silence(rate, 6, frames);
                sound.channels[2].fill(0.5);
                Ok(sound)
            }
        }
        let mut info = open_path(&y4m_no_temp(32, 24, 1, "speech")).expect("a small video").info().clone();
        let codec = "AAC-LC".to_owned();
        info.audio_streams =
            vec![filmcraft_media::AudioStreamInfo { label: Default::default(), sample_rate: 48_000, channels: 6, codec, bits_per_sample: None }];
        let mut sound = MediaAudio::open(Arc::new(Speech(info)), 0, 48_000, 1.0).expect("a sound");
        let chunk = sound.next_chunk().expect("it decodes").expect("a chunk");
        let stereo = chunk.layout.to_stereo(&chunk.samples);
        assert!(!stereo.is_empty() && stereo.iter().all(|sample| *sample > 0.1), "{:?}", stereo.first());
    }

    /// A film with no file: the time only passes while it decodes, and each picture says which it is.
    struct Film {
        info: filmcraft_media::MediaInfo,
        picture: VideoFrame,
        clock: Arc<Clock>,
        /// Seconds of the clock each picture takes.
        cost: f64,
        /// One picture in so many is needed by the others.
        needed: usize,
        /// The pictures the decoder refuses.
        refused: std::ops::Range<usize>,
        /// The next picture the decoder would take, in order.
        next: Mutex<usize>,
        /// Every request: the picture, and what the clock said when it was ready.
        asked: Mutex<Vec<(usize, f64)>>,
    }

    impl Film {
        const FPS: f64 = 25.0;

        fn new(tag: &str, seconds: f64, cost: f64) -> Self {
            let small = open_path(&y4m_no_temp(32, 24, 1, tag)).expect("a small video");
            let picture = (*small.video_frame(FrameRequest::full(Tick::ZERO)).expect("a picture")).clone();
            let mut info = small.info().clone();
            info.duration = Tick::from_seconds_f64(seconds);
            Self {
                info,
                picture,
                clock: Arc::new(Clock::default()),
                cost,
                needed: 2,
                refused: 0..0,
                next: Mutex::new(0),
                asked: Mutex::new(Vec::new()),
            }
        }

        /// Moves the clock, not in the middle of a picture: the thread would put it back.
        fn set_clock(&self, secs: f64) {
            let _between_pictures = self.next.lock().unwrap();
            self.clock.publish(secs);
        }

        /// What picture `n` has in its first sample.
        fn mark(n: usize) -> u8 {
            (n % 251) as u8
        }
    }

    impl filmcraft_media::MediaSource for Film {
        fn info(&self) -> &filmcraft_media::MediaInfo {
            &self.info
        }

        /// What is needed by no other is left out on the way to one that is late.
        fn video_frame(&self, request: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
            let n = (request.time.seconds() * Self::FPS + 0.01) as usize;
            let mut next = self.next.lock().unwrap();
            let from = if n < *next { n } else { *next };
            let late = filmcraft_media::cancel::catch_up().is_some();
            let decoded = (from..n).filter(|k| !late || k % self.needed == 0).count() + 1;
            *next = n + 1;
            self.clock.publish(self.clock.position() + decoded as f64 * self.cost);
            self.asked.lock().unwrap().push((n, self.clock.position()));
            if self.refused.contains(&n) {
                return Err(MediaError::Decode(format!("picture {n}")));
            }
            let mut frame = self.picture.clone();
            if let PixelData::Yuv8 { planes, .. } = &mut frame.data {
                Arc::make_mut(&mut planes[0])[0] = Self::mark(n);
            }
            Ok(Arc::new(frame))
        }

        fn audio(&self, _: i64, _: usize, _: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            Err(filmcraft_media::MediaError::NoStream("audio"))
        }
    }

    /// A keyframe every 4 s.
    struct Keyframes(Film);
    impl filmcraft_media::MediaSource for Keyframes {
        fn info(&self) -> &filmcraft_media::MediaInfo {
            self.0.info()
        }
        fn video_frame(&self, request: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
            let n = (request.time.seconds() * Film::FPS + 0.01) as usize;
            if n % 100 == 0 {
                // It starts again here.
                *self.0.next.lock().unwrap() = n;
            }
            self.0.video_frame(request)
        }
        fn audio(&self, _: i64, _: usize, _: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            Err(MediaError::NoStream("audio"))
        }
        fn keyframe_between(&self, after: Tick, until: Tick) -> Option<Tick> {
            Some(Tick::from_seconds_f64((until.seconds() / 4.0).floor() * 4.0)).filter(|at| *at > after)
        }
    }

    fn play(film: &Arc<Film>, start: f64) -> (VideoPipeline, Arc<Metrics>) {
        let source: SharedSource = film.clone();
        let info = VideoInfo::from_media(film.info()).expect("video");
        let metrics = Arc::new(Metrics::new());
        let pipeline = spawn(&source, info, true, start, metrics.clone(), film.clock.clone()).expect("a thread");
        (pipeline, metrics)
    }

    fn next_message(pipeline: &VideoPipeline) -> VideoMsg {
        pipeline.rx.recv_timeout(Duration::from_secs(20)).expect("the thread says something")
    }

    /// Waits for the thread to have seen every command: it lowers the flag that came with the last one, and then takes them
    /// all before it decodes anything.
    fn attended(pipeline: &VideoPipeline) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while pipeline.cancel.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "the thread takes no command");
            pipeline.drain();
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Everything until the end, as time and mark.
    fn pictures(pipeline: &VideoPipeline) -> Vec<(f64, u8)> {
        let mut all = Vec::new();
        loop {
            match next_message(pipeline) {
                VideoMsg::Frame { frame, .. } => match &frame.planes {
                    Planes::U8(planes) => all.push((frame.pts, planes[0][0])),
                    Planes::U16(_) => panic!("8 bits"),
                },
                VideoMsg::End { .. } => return all,
                VideoMsg::Error { detail, .. } => panic!("{detail}"),
            }
        }
    }

    /// A decoder that gives 20 pictures a second for a film of 25: the picture stays with the sound to the end, and what
    /// it shows is the film's, each at its time.
    #[test]
    fn a_slow_decoder_stays_with_the_sound() {
        let film = Arc::new(Film::new("slow", 60.0, 1.0 / 20.0));
        let (pipeline, metrics) = play(&film, 0.0);
        let shown = pictures(&pipeline);
        for (n, ready) in film.asked.lock().unwrap().iter() {
            let late = ready - *n as f64 / Film::FPS;
            assert!(late < 0.6, "picture {n} was {late:.2} s late");
        }
        assert!(shown.len() > 600, "only {} pictures", shown.len());
        assert!(shown.windows(2).all(|pair| pair[0].0 < pair[1].0), "out of order");
        for (pts, mark) in &shown {
            assert_eq!(*mark, Film::mark((pts * Film::FPS + 0.01) as usize), "the picture at {pts} is another one");
        }
        assert_eq!(metrics.snapshot().dropped as usize + shown.len(), 1500, "each picture is shown or counted as dropped");
    }

    /// Half as fast as the film, whose every picture is needed by the next: it goes to the keyframe the file tells of, and
    /// what it shows there is the keyframe.
    #[test]
    fn a_very_slow_decoder_goes_to_the_keyframes() {
        let film = Arc::new(Keyframes(Film { needed: 1, ..Film::new("keyframes", 120.0, 2.0 / Film::FPS) }));
        let source: SharedSource = film.clone();
        let info = VideoInfo::from_media(film.info()).expect("video");
        let pipeline = spawn(&source, info, true, 0.0, Arc::new(Metrics::new()), film.0.clock.clone()).expect("a thread");
        let shown = pictures(&pipeline);
        let asked = film.0.asked.lock().unwrap();
        // 80 pictures until one is worth going to, the 4 s that the next may take to come, and what was skipped on the way,
        // as only the clock of the test is slow: a minute, if it never went to one.
        for (n, ready) in asked.iter() {
            let late = ready - *n as f64 / Film::FPS;
            assert!(late < 10.0, "picture {n} was {late:.2} s late");
        }
        assert!(shown.iter().zip(shown.iter().skip(1)).any(|(a, b)| b.0 - a.0 > 3.0 && (b.0 / 4.0).fract() < 1e-6), "it never went to a keyframe");
        assert!(shown.last().is_some_and(|(pts, _)| *pts > 110.0), "{:?}", shown.last());
    }

    /// The pictures of [`Coded`], one byte each: 1 for one that no other needs.
    struct Samples {
        needed: usize,
        count: usize,
        picture: VideoFrame,
        clock: Arc<Clock>,
    }

    impl filmcraft_codecs::gop::VideoSamples for Samples {
        fn count(&self) -> usize {
            self.count
        }
        fn pts(&self, i: usize) -> i64 {
            i as i64
        }
        fn sync_before(&self, _: usize) -> usize {
            0
        }
        fn sample_at(&self, t: i64) -> Option<usize> {
            usize::try_from(t).ok().filter(|i| *i < self.count)
        }
        fn read(&self, i: usize) -> filmcraft_codecs::Result<Vec<u8>> {
            Ok(vec![u8::from(!i.is_multiple_of(self.needed))])
        }
        fn make_decoder(&self) -> filmcraft_codecs::Result<Box<dyn filmcraft_codecs::VideoDecoder>> {
            Ok(Box::new(TwentyASecond { picture: self.picture.clone(), clock: self.clock.clone() }))
        }
    }

    struct TwentyASecond {
        picture: VideoFrame,
        clock: Arc<Clock>,
    }

    impl filmcraft_codecs::VideoDecoder for TwentyASecond {
        fn decode(&mut self, _: &[u8], pts: i64) -> filmcraft_codecs::Result<Vec<filmcraft_codecs::DecodedFrame>> {
            self.clock.publish(self.clock.position() + 1.0 / 20.0);
            Ok(vec![filmcraft_codecs::DecodedFrame { pts, frame: self.picture.clone(), draft: false }])
        }
        fn flush(&mut self) -> Vec<filmcraft_codecs::DecodedFrame> {
            Vec::new()
        }
        fn reset(&mut self) {}
        fn name(&self) -> &str {
            "twenty a second"
        }
        fn is_disposable(&self, sample: &[u8]) -> bool {
            sample == [1]
        }
    }

    /// A film that goes through the decoding of the fork, whose counters tell what was left out.
    struct Coded {
        info: filmcraft_media::MediaInfo,
        pictures: filmcraft_codecs::gop::GopCache,
        samples: Samples,
    }

    impl filmcraft_media::MediaSource for Coded {
        fn info(&self) -> &filmcraft_media::MediaInfo {
            &self.info
        }
        fn video_frame(&self, request: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
            let n = (request.time.seconds() * Film::FPS + 0.01) as i64;
            let late = filmcraft_media::cancel::catch_up().map(|_| n);
            self.pictures.frame_late(&self.samples, n, late).map_err(|e| MediaError::Decode(e.to_string()))
        }
        fn audio(&self, _: i64, _: usize, _: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            Err(MediaError::NoStream("audio"))
        }
    }

    /// 20 pictures a second for a film of 25, for a minute. With pictures to leave out it stays with the sound; with none it
    /// shows what it decodes, but for the few it takes to find out.
    #[test]
    fn what_the_decoder_left_out_tells_whether_to_skip() {
        for needed in [2, 1] {
            let Film { info, picture, clock, .. } = Film::new("coded", 60.0, 0.0);
            let samples = Samples { needed, count: 1500, picture, clock: clock.clone() };
            let source: SharedSource = Arc::new(Coded { info, pictures: filmcraft_codecs::gop::GopCache::new(None), samples });
            let info = VideoInfo::from_media(source.info()).expect("video");
            let metrics = Arc::new(Metrics::new());
            let pipeline = spawn(&source, info, true, 0.0, metrics.clone(), clock.clone()).expect("a thread");
            pictures(&pipeline);
            let (given_up, over) = (metrics.snapshot().dropped, clock.position());
            if needed == 2 {
                assert!(over < 61.0, "the film of 60 s took {over:.1}");
            } else {
                assert!((4..40).contains(&given_up), "{given_up} pictures were decoded and not shown");
            }
        }
    }

    /// The window is minimized: the sound goes on and no picture is decoded. Back on the screen, the first one is that of
    /// the sound.
    #[test]
    fn a_film_nobody_sees_is_not_decoded() {
        let film = Arc::new(Film::new("unseen", 60.0, 0.0));
        let (mut pipeline, _) = play(&film, 0.0);
        assert!(matches!(next_message(&pipeline), VideoMsg::Frame { .. }));
        pipeline.watch(false, 0.0);
        // What it had already asked for ends, and may still fill the channel.
        attended(&pipeline);
        pipeline.drain();
        let requests = || film.asked.lock().unwrap().len();
        let before = requests();
        // A seek of the control channel does not wake it either: were it awake, it would decode between one and the next.
        for secs in 1..=30 {
            film.set_clock(f64::from(secs));
            pipeline.seek(f64::from(secs));
            attended(&pipeline);
        }
        assert_eq!(requests(), before);
        assert!(pipeline.try_recv().is_none());
        film.set_clock(32.0);
        pipeline.watch(true, 32.0);
        // Between the two commands of `watch` it may decode one of the place before, which the window leaves out.
        let shown = loop {
            match next_message(&pipeline) {
                VideoMsg::Frame { frame, generation } if generation == pipeline.generation => break frame.pts,
                VideoMsg::Frame { .. } => {}
                other => panic!("{other:?}"),
            }
        };
        assert!((shown - 32.0).abs() < 1e-9, "{shown}");
    }

    /// With no sound, the end of the film is the thread's to say, also when nobody sees it.
    #[test]
    fn a_silent_film_nobody_sees_still_ends() {
        let film = Arc::new(Film::new("unseen-end", 60.0, 0.0));
        let source: SharedSource = film.clone();
        let info = VideoInfo::from_media(film.info()).expect("video");
        let mut pipeline = spawn(&source, info, false, 0.0, Arc::new(Metrics::new()), film.clock.clone()).expect("a thread");
        pipeline.watch(false, 0.0);
        film.set_clock(60.5);
        let deadline = Instant::now() + Duration::from_secs(20);
        while !matches!(next_message(&pipeline), VideoMsg::End { .. }) {
            assert!(Instant::now() < deadline);
        }
    }

    /// A damaged stretch in the middle: the film goes on after it.
    #[test]
    fn a_refused_picture_does_not_end_the_film() {
        for refused in [100..101, 100..400, 0..50] {
            let film = Arc::new(Film { refused: refused.clone(), ..Film::new("refused", 40.0, 1.0 / 24.0) });
            let (pipeline, _) = play(&film, 0.0);
            let shown = pictures(&pipeline);
            assert!(shown.last().is_some_and(|(pts, _)| *pts > 39.0), "{refused:?}: stopped at {:?}", shown.last());
            assert!(shown.iter().any(|(pts, _)| (pts * Film::FPS) as usize <= refused.end + 5 && (pts * Film::FPS + 0.01) as usize >= refused.end));
        }
    }

    /// Nothing but damage is given up on, sooner when nothing was ever shown.
    #[test]
    fn a_film_that_is_all_refused_is_given_up() {
        for (refused, at) in [(0..usize::MAX, REFUSED_AT_FIRST_SECS), (50..usize::MAX, 2.0 + REFUSED_SECS)] {
            let film = Arc::new(Film { refused, ..Film::new("all-refused", 600.0, 1.0 / 24.0) });
            let (pipeline, _) = play(&film, 0.0);
            loop {
                match next_message(&pipeline) {
                    VideoMsg::Frame { .. } => {}
                    VideoMsg::Error { .. } => break,
                    VideoMsg::End { .. } => panic!("it did not end"),
                }
            }
            let last = film.asked.lock().unwrap().last().map(|(n, _)| *n as f64 / Film::FPS).unwrap_or_default();
            assert!((last - at).abs() < 1.0, "given up at {last:.2} s");
        }
    }

    /// A picture that came out of the decoder cut short is refused here, before the graphics card sees it.
    #[test]
    fn a_picture_that_is_not_whole_is_refused() {
        let whole = Film::new("whole", 1.0, 0.0).picture;
        assert!(frame_planes(&whole, 0.0).is_ok());
        let mut cut = whole.clone();
        if let PixelData::Yuv8 { planes, .. } = &mut cut.data {
            Arc::make_mut(&mut planes[1]).truncate(3);
        }
        assert!(matches!(frame_planes(&cut, 0.0), Err((false, _))));
        assert!(matches!(frame_planes(&VideoFrame { width: 0, ..whole }, 0.0), Err((false, _))));
        assert!(matches!(frame_planes(&VideoFrame::rgba8(1, 1, vec![0; 4]), 0.0), Err((true, _))));
    }

    /// One seek after another: the decoder gives up the way to the first ones, and none is taken for a refused picture.
    #[test]
    fn a_new_seek_cancels_the_one_before() {
        /// Takes for ever to get anywhere but to the start, unless it is told to give up.
        struct Slow(Film);
        impl filmcraft_media::MediaSource for Slow {
            fn info(&self) -> &filmcraft_media::MediaInfo {
                self.0.info()
            }
            fn video_frame(&self, request: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
                let deadline = Instant::now() + Duration::from_secs(20);
                while (10.0..40.0).contains(&request.time.seconds()) {
                    if filmcraft_media::cancel::cancelled() {
                        return Err(MediaError::Cancelled);
                    }
                    assert!(Instant::now() < deadline, "nobody cancelled it");
                    std::thread::sleep(Duration::from_millis(1));
                }
                self.0.video_frame(request)
            }
            fn audio(&self, _: i64, _: usize, _: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
                Err(MediaError::NoStream("audio"))
            }
        }
        let film = Film::new("seeks", 60.0, 0.0);
        let (clock, info) = (film.clock.clone(), VideoInfo::from_media(film.info()).expect("video"));
        let slow = Arc::new(Slow(film));
        let source: SharedSource = slow.clone();
        let mut pipeline = spawn(&source, info, true, 0.0, Arc::new(Metrics::new()), clock.clone()).expect("a thread");
        assert!(matches!(next_message(&pipeline), VideoMsg::Frame { .. }));
        for secs in [10.0, 20.0, 30.0, 50.0] {
            slow.0.set_clock(secs);
            pipeline.seek(secs);
            std::thread::sleep(Duration::from_millis(20));
        }
        loop {
            match next_message(&pipeline) {
                VideoMsg::Frame { frame, generation } if generation == pipeline.generation => {
                    assert!((frame.pts - 50.0).abs() < 1e-9, "{}", frame.pts);
                    break;
                }
                VideoMsg::Frame { .. } => {}
                other => panic!("{other:?}"),
            }
        }
        let asked: Vec<usize> = slow.0.asked.lock().unwrap().iter().map(|(n, _)| *n).collect();
        assert!(asked.iter().all(|n| *n < 250 || *n >= 1250), "{asked:?}");
        // Closing the file does not wait for it either.
        slow.0.set_clock(20.0);
        pipeline.seek(20.0);
        let ended = Arc::downgrade(&slow);
        drop((pipeline, source, slow));
        let deadline = Instant::now() + Duration::from_secs(10);
        while ended.strong_count() > 0 {
            assert!(Instant::now() < deadline, "the thread is still decoding");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Below the normal priority the thread never runs while other programs keep every processor busy: the sound went on with
    /// no picture at all.
    #[cfg(windows)]
    #[test]
    fn the_thread_of_the_pictures_has_the_normal_priority() {
        use windows::Win32::System::Threading::{GetCurrentThread, GetThreadPriority, THREAD_PRIORITY_NORMAL};
        struct Watched(Film, Mutex<Vec<i32>>);
        impl filmcraft_media::MediaSource for Watched {
            fn info(&self) -> &filmcraft_media::MediaInfo {
                self.0.info()
            }
            fn video_frame(&self, request: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
                // SAFETY: the pseudo-handle of the current thread is always valid.
                self.1.lock().unwrap().push(unsafe { GetThreadPriority(GetCurrentThread()) });
                self.0.video_frame(request)
            }
            fn audio(&self, _: i64, _: usize, _: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
                Err(MediaError::NoStream("audio"))
            }
        }
        let film = Arc::new(Watched(Film::new("priority", 10.0, 0.0), Mutex::default()));
        let source: SharedSource = film.clone();
        let info = VideoInfo::from_media(film.info()).expect("video");
        let pipeline = spawn(&source, info, true, 0.0, Arc::new(Metrics::new()), film.0.clock.clone()).expect("a thread");
        assert!(matches!(next_message(&pipeline), VideoMsg::Frame { .. }));
        assert_eq!(film.1.lock().unwrap().first(), Some(&THREAD_PRIORITY_NORMAL.0));
    }

    /// After a seek the first picture is the one that was asked for, with the clock already past it and past a keyframe.
    #[test]
    fn a_seek_shows_the_picture_it_asked_for() {
        let film = Arc::new(Keyframes(Film::new("exact", 60.0, 0.5)));
        let source: SharedSource = film.clone();
        let info = VideoInfo::from_media(film.info()).expect("video");
        let mut pipeline = spawn(&source, info, true, 0.0, Arc::new(Metrics::new()), film.0.clock.clone()).expect("a thread");
        assert!(matches!(next_message(&pipeline), VideoMsg::Frame { .. }));
        film.0.set_clock(41.0);
        pipeline.seek(30.0);
        let generation = pipeline.generation;
        let first = loop {
            match next_message(&pipeline) {
                VideoMsg::Frame { frame, generation: g } if g == generation => break frame.pts,
                VideoMsg::Frame { .. } => {}
                other => panic!("{other:?}"),
            }
        };
        assert!((first - 30.0).abs() < 1e-9, "{first}");
    }

    /// Gera um Y4M minúsculo (4:2:0, 3 frames) e exercita o caminho real
    /// abrir → pedir frames → planos YUV8 → 3 frames em sequência.
    #[test]
    fn abre_e_decodifica_um_y4m_pequeno() {
        let (w, h) = (32u32, 24u32);
        let name = y4m_no_temp(w, h, 3, "small");

        let source = open_path(&name).expect("abrir Y4M");
        let info = source.info();
        let vinfo = VideoInfo::from_media(info).expect("vídeo");
        assert_eq!((vinfo.width, vinfo.height), (w, h));
        assert!((vinfo.fps - 25.0).abs() < 1e-9, "{vinfo:?}");

        let pipeline = spawn(&source, vinfo, false, 0.0, Arc::new(Metrics::new()), free_clock()).expect("spawn");
        let mut frames = 0;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while frames < 3 && std::time::Instant::now() < deadline {
            match pipeline.rx.recv_timeout(Duration::from_millis(500)) {
                Ok(VideoMsg::Frame { frame, generation }) => {
                    assert_eq!(generation, 0);
                    assert_eq!((frame.width, frame.height), (w, h));
                    assert_eq!(frame.bits, 8);
                    assert_eq!(frame.planes.samples(0), (w * h) as usize);
                    assert_eq!(frame.planes.samples(1), ((w.div_ceil(2)) * h.div_ceil(2)) as usize);
                    frames += 1;
                }
                Ok(VideoMsg::End { .. }) => break,
                Ok(VideoMsg::Error { detail, .. }) => panic!("decodificação falhou: {detail}"),
                Err(e) => panic!("sem frame do worker: {e}"),
            }
        }
        assert_eq!(frames, 3, "três frames do Y4M");
    }

    /// Pacing: com o relógio parado o decode não pode decodificar o arquivo
    /// inteiro (é isso que enchia a memória e esfomeava a UI). Avançar o
    /// relógio libera os frames.
    #[test]
    fn pacing_segura_o_decode_no_relogio() {
        let name = y4m_no_temp(32, 24, 60, "pace");
        let source = open_path(&name).expect("abrir Y4M");
        let vinfo = VideoInfo::from_media(source.info()).expect("vídeo");
        let clock = Arc::new(Clock::default());
        clock.publish(0.0);
        let pipeline = spawn(&source, vinfo, false, 0.0, Arc::new(Metrics::new()), clock.clone()).expect("spawn");

        // ~350 ms de lead a 25 fps = ~9 frames; com o relógio parado, muitos
        // menos que os 60 do arquivo chegam.
        let mut early = 0;
        while pipeline.rx.recv_timeout(Duration::from_millis(300)).is_ok() {
            early += 1;
        }
        assert!(early > 0, "o primeiro frame precisa chegar");
        assert!(early < 40, "decode não pode correr o arquivo com o relógio parado (chegou {early})");

        // Avançar o relógio libera o resto.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut total = early;
        while total < 60 && std::time::Instant::now() < deadline {
            clock.publish(total as f64 / 25.0);
            match pipeline.rx.recv_timeout(Duration::from_millis(500)) {
                Ok(VideoMsg::Frame { .. }) => total += 1,
                Ok(VideoMsg::End { .. }) | Ok(VideoMsg::Error { .. }) => break,
                Err(_) => break,
            }
        }
        assert_eq!(total, 60, "o relógio avançando precisa liberar todos os frames (antes {early})");
    }

    /// Container inválido vira erro, não panic.
    #[test]
    fn arquivo_corrompido_vira_erro() {
        let path = crate::scratch::folder("bad").join("video.mp4");
        assert!(std::fs::write(&path, b"isto nao e um mp4").is_ok());
        let result = open_path(&path.to_string_lossy());
        assert!(result.is_err(), "arquivo inválido precisa falhar");
    }
}
