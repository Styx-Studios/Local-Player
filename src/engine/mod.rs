//! Motor de reprodução — fases 2 (áudio) e 3 (vídeo).
//!
//! Arquitetura (plano em `docs/planos/plano-local-player-rs.md`):
//!
//! ```text
//! UI ──Cmd──▶ thread do motor ──decode áudio──▶ SampleRing ──▶ callback do cpal
//! │              └── abre o container ──Event::VideoOpened──▶ thread de vídeo
//! │                                                          (decode + ring de 4)
//! └──Event───── relógio (áudio, ou parede sem faixa de áudio) ──▶ UI escolhe o frame
//! ```
//!
//! - **Thread própria** dona do decoder de áudio e do stream: recebe [`Cmd`] por
//!   canal e devolve [`Event`] por outro. A UI nunca bloqueia em I/O de mídia.
//! - **Container de vídeo** (MP4/MOV/MKV/WebM/AVI/TS): aberto uma vez pelo hub do
//!   FilmCraft; o áudio sai de lá também (AAC/MP3/Opus/AC-3/E-AC-3/FLAC/Vorbis/PCM)
//!   e o vídeo roda numa thread separada (`engine::video`).
//! - **Arquivos só de áudio** continuam no caminho da fase 2 (symphonia; Opus em
//!   Ogg pelo FilmCraft) com resample linear quando a taxa difere do device.
//! - **Relógio mestre** = frames consumidos pelo callback (`SampleRing::played`).
//!   Sem faixa de áudio (vídeo mudo), o relógio é de parede, publicado nesta
//!   thread e congelado na pausa.
//! - **Ring SPSC sem lock** no callback; o decoder dorme enquanto o ring está
//!   cheio (o loop espera 10 ms no canal de comandos e tenta de novo).
//! - **Fim de faixa** → [`Event::TrackEnded`], ou [`Event::TrackFailed`] se ela
//!   não pôde seguir → a UI avança a playlist (o motor não conhece a playlist).
//!   Vídeo mudo: a UI trata o `End` do pipeline.
//!
//! Limitações documentadas: legendas ficam para a fase 4; RGBA (Motion JPEG)
//! não é renderizado na fase 3; seek que falha vira [`Event::SeekFailed`]
//! (aviso não-fatal) e a faixa continua — nunca vira fim de faixa.

mod audio_tracks;
mod catch_up;
mod channels;
mod decoder;
mod diag;
mod error;
mod file;
mod formats;
// The real sound output is not in the test program.
#[cfg_attr(test, path = "output_double.rs")]
mod output;
mod resample;
mod ring;
mod transport;
mod video;

pub use audio_tracks::AudioTrackInfo;
pub use diag::{BenchReport, BenchSound, ProbeReport, bench, bench_sound, probe};
pub use error::{EngineError, ErrorKind};
pub use file::{MediaFile, Wanted};
pub use formats::is_transport_stream;
pub use transport::Transport;
pub use video::{VideoInfo, VideoMsg, VideoPipeline};

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::metrics::{Metrics, TrackInfo};
use resample::LinearResampler;
use ring::{SampleRing, secs_to_frames};

/// Teto do cache de frames decodificados do fork do FilmCraft (por faixa).
///
/// O fork já tem teto (384 MB por cache / 1 GB no processo), mas para um player
/// isso é folgado demais: 384 MB de frames + o working set do decoder + a UI é
/// o que uma máquina pequena sente como "quase congelou". O padrão aqui é
/// 128 MB; `LOCALPLAYER_FRAME_CACHE_MB` ajusta (0 = teto original do fork).
const DEFAULT_FRAME_CACHE_MB: usize = 128;

/// Aplica o orçamento do cache de frames (chamado no arranque, antes de abrir
/// qualquer faixa: o fork lê a configuração ao criar o cache).
pub fn configure_frame_cache() {
    let mb = std::env::var("LOCALPLAYER_FRAME_CACHE_MB").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(DEFAULT_FRAME_CACHE_MB);
    let bytes = mb.saturating_mul(1024 * 1024);
    filmcraft_codecs::gop::set_frame_cache_budget(bytes);
}

/// Threads do pool de decode do fork do FilmCraft (rayon), que por padrão usa
/// TODOS os núcleos (`available_parallelism`) e disputa CPU com a UI, o áudio e
/// o que mais estiver rodando na máquina.
///
/// `LOCALPLAYER_DECODE_THREADS=N` limita o pool a N threads; `0` (padrão) fica
/// no automático do fork. Vale a partir do próximo arranque: o pool do rayon é
/// construído uma vez, na primeira decodificação (por isso a chamada é no
/// arranque, antes de qualquer mídia abrir). Medido com o `--bench` no
/// ROADMAP.
pub fn configure_decode_threads() {
    let n = std::env::var("LOCALPLAYER_DECODE_THREADS").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0);
    // Dois pools no fork: o que agenda o decode de cada cache (gop) e os pools
    // de worker dos PRÓPRIOS codecs (h264-*, hevc-*, vp9-*, av1-*) — são estes
    // que comem a CPU. O mesmo limite vale para os dois.
    filmcraft_codecs::gop::set_decode_pool_threads(n);
    filmcraft_codecs::set_decoder_threads(n);
    let mode = if n == 0 { "auto (todos os nucleos)".to_string() } else { format!("limite de {n} thread(s)") };
    say!("decode: pool e codecs {mode}");
}

/// Comandos da UI para o motor.
enum Cmd {
    /// Abre `path` (posição inicial em segundos) e toca.
    Play {
        path: String,
        start_at: f64,
        /// Language of the audio track to start with (the user's last choice); empty = none.
        audio_language: String,
    },
    /// Switches the current track's audio to stream `n` of the container, at the current position.
    AudioStream(usize),
    Pause,
    Resume,
    Stop,
    /// Salta para `secs` na faixa atual.
    Seek(f64),
    /// Ganho linear 0..=1.
    Volume(f32),
    Mute(bool),
}

/// Eventos do motor para a UI.
#[derive(Debug)]
pub enum Event {
    /// Duração da faixa aberta (0 = desconhecida).
    DurationKnown(f64),
    /// Posição atual (relógio mestre) — enviada a cada ~250 ms.
    PositionHint { position: f64, duration: f64 },
    /// Mudança de transporte (tocando/pausado/parado).
    State(Transport),
    /// A faixa tocou até o fim: a UI decide o próximo passo.
    TrackEnded,
    /// The track can't go on, or didn't open (an [`Event::Error`] came before, with why): it is over, and has not
    /// ended.
    TrackFailed,
    /// Falha — a UI mostra a mensagem i18n correspondente ao [`ErrorKind`].
    Error(EngineError),
    /// Busca recusada (alvo além do fim etc.): **não** é fim de faixa. A
    /// faixa continua tocando em `position`; a UI mostra um aviso.
    SeekFailed { position: f64 },
    /// O container tem vídeo: a UI passa a dirigir o pipeline (frame por PTS).
    VideoOpened(VideoPipeline),
    /// The container's audio tracks and the one playing (sent on open and after each switch; only for
    /// containers, an audio-only file has one track and sends nothing).
    AudioTracks { path: String, tracks: Vec<AudioTrackInfo>, active: usize },
}

/// An event on its way to the UI, with the number of the `play` or `stop` that the engine was at. The sound output is of
/// no file, and what it says has none.
struct Sent {
    of: Option<u64>,
    /// [`Asked::leap`] of the command the engine was at.
    leap: u64,
    event: Event,
}

/// What the UI had asked for when it sent a command.
#[derive(Clone, Copy, Debug, Default)]
struct Asked {
    /// The number of the last `play` or `stop`.
    of: u64,
    /// The number of the last time it moved the clock ([`Clock::leap`]).
    leap: u64,
}

/// Where the engine sends its events.
#[derive(Clone)]
struct Events {
    tx: Sender<Sent>,
    of: Option<u64>,
    leap: u64,
    /// The last `play` or `stop` there was, which may be later than the one the engine is at.
    last: Arc<AtomicU64>,
}

impl Events {
    fn send(&self, event: Event) {
        // The app may be closing: nobody is left to tell.
        let _ = self.tx.send(Sent { of: self.of, leap: self.leap, event });
    }

    fn of_no_file(&self) -> Self {
        Self { of: None, ..self.clone() }
    }

    /// What is being done now, for as long as nothing else is asked for.
    fn wanted(&self) -> Wanted {
        Wanted::new(self.of.unwrap_or_default(), self.last.clone())
    }
}

/// Relógio mestre visto pela UI: o ring de áudio quando há faixa de áudio;
/// senão o relógio de parede publicado pela thread do motor (vídeo mudo).
#[derive(Default)]
struct Clock {
    now: Mutex<Now>,
    wall: AtomicU64,
}

#[derive(Default)]
struct Now {
    audio: Option<Arc<SampleRing>>,
    /// How many times the UI moved the clock.
    leap: u64,
    /// Where it moved it last, until the engine gets there. Meanwhile the engine still plays, and publishes, the place
    /// of before: a decoder that read it would run after a place nobody is at, and wait there for the clock.
    to: Option<f64>,
}

impl Clock {
    fn now(&self) -> std::sync::MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn set_audio(&self, ring: Option<Arc<SampleRing>>) {
        self.now().audio = ring;
    }

    fn position(&self) -> f64 {
        let now = self.now();
        match (now.to, now.audio.as_ref()) {
            (Some(to), _) => to,
            (None, Some(ring)) => ring.position_secs(),
            (None, None) => f64::from_bits(self.wall.load(Ordering::Acquire)),
        }
    }

    /// The clock is at `secs`, whatever the engine says, until the engine has done what goes with this.
    fn leap(&self, secs: f64) {
        let mut now = self.now();
        now.leap += 1;
        now.to = Some(if secs.is_finite() { secs.max(0.0) } else { 0.0 });
    }

    fn last_leap(&self) -> u64 {
        self.now().leap
    }

    /// The engine has not got to where the clock was moved.
    fn leaping(&self) -> bool {
        self.now().to.is_some()
    }

    /// The engine did what was asked up to `leap`: if the clock was not moved since, it is the engine's again.
    fn landed(&self, leap: u64) {
        let mut now = self.now();
        if now.leap == leap {
            now.to = None;
        }
    }

    /// Posição de parede (sem áudio), publicada pela thread do motor.
    fn publish(&self, secs: f64) {
        let secs = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
        self.wall.store(secs.to_bits(), Ordering::Release);
    }

    /// Seek imediato: a UI e o pipeline de vídeo não esperam o comando chegar.
    fn jump(&self, secs: f64) {
        self.leap(secs);
        let secs = self.position();
        if let Some(ring) = self.now().audio.as_ref() {
            ring.flush(secs_to_frames(secs, ring.rate()));
        }
    }

    /// The engine moves the `ring` of the clock to `secs` with no [`Clock::leap`] to cover it: nobody reads the clock half
    /// way, with the new stretch counted from the base of the one before.
    fn turn(&self, ring: &SampleRing, secs: f64) {
        let _nobody_reads = self.now();
        ring.flush(secs_to_frames(secs, ring.rate()));
    }
}

/// Handle da UI para o motor. Só fala por canais; o motor roda numa thread.
pub struct PlayerEngine {
    cmd: Option<Sender<(Asked, Cmd)>>,
    ev: Receiver<Sent>,
    /// The number of the last `play` or `stop`. What the engine says of the file before it doesn't count any more:
    /// its duration, its position or its end would be taken as this one's. The engine sees it at once, and leaves what it
    /// was opening.
    asked: Arc<AtomicU64>,
    clock: Arc<Clock>,
    /// There was a seek since the last `play`.
    sought: bool,
    transport: Transport,
    position: f64,
    duration: f64,
}

impl Default for PlayerEngine {
    fn default() -> Self {
        Self::new(Arc::new(Metrics::new()))
    }
}

impl PlayerEngine {
    pub fn new(metrics: Arc<Metrics>) -> Self {
        let (cmd_tx, cmd_rx) = channel();
        let (ev_tx, ev_rx) = channel();
        let asked = Arc::new(AtomicU64::new(0));
        let events = Events { tx: ev_tx, of: None, leap: 0, last: asked.clone() };
        let engine = events.clone();
        let clock = Arc::new(Clock::default());
        let shared = clock.clone();
        let spawned = std::thread::Builder::new().name("audio-engine".into()).spawn(move || run(cmd_rx, engine, shared, metrics));
        let cmd = match spawned {
            Ok(_) => Some(cmd_tx),
            Err(e) => {
                // Sem thread não há quem leia comandos nem emita eventos.
                events.send(Event::Error(EngineError::EngineStopped(format!("engine thread: {e}"))));
                None
            }
        };
        Self { cmd, ev: ev_rx, asked, clock, sought: false, transport: Transport::Stopped, position: 0.0, duration: 0.0 }
    }

    /// Sem a thread do motor (nem saída de áudio): os comandos caem no vazio. Para os testes de UI, que montam o
    /// app inteiro num runner sem placa de som (abrir a saída de áudio lá derruba o processo).
    #[cfg(test)]
    pub fn detached() -> Self {
        Self::scripted().0
    }

    /// The same, and what says what the engine would: an event, of the `play` or `stop` with that number (the first is
    /// 1).
    #[cfg(test)]
    pub fn scripted() -> (Self, impl Fn(u64, Event)) {
        let (engine, says) = Self::wired();
        let clock = engine.clock.clone();
        (engine, move |of, event| Events { of: Some(of), leap: clock.last_leap(), ..says.clone() }.send(event))
    }

    #[cfg(test)]
    fn wired() -> (Self, Events) {
        let (tx, ev) = channel();
        let engine = Self {
            cmd: None,
            ev,
            asked: Arc::default(),
            clock: Arc::new(Clock::default()),
            sought: false,
            transport: Transport::Stopped,
            position: 0.0,
            duration: 0.0,
        };
        let says = Events { tx, of: None, leap: 0, last: engine.asked.clone() };
        (engine, says)
    }

    fn send(&self, cmd: Cmd) {
        if let Some(tx) = &self.cmd {
            let _ = tx.send((Asked { of: self.asked.load(Ordering::Acquire), leap: self.clock.last_leap() }, cmd));
        }
    }

    /// The file that is open now, or being opened, until another one is or it is stopped.
    pub fn wanted(&self) -> Wanted {
        Wanted::new(self.asked.load(Ordering::Acquire), self.asked.clone())
    }

    /// Abre `path` e toca a partir de `start_at` segundos. `audio_language` is the language of the audio
    /// track to prefer when the container has several (empty = the default-flagged one).
    pub fn play(&mut self, path: &str, start_at: f64, audio_language: &str) {
        self.position = start_at.max(0.0);
        self.duration = 0.0;
        self.asked.fetch_add(1, Ordering::AcqRel);
        self.sought = false;
        self.clock.set_audio(None);
        self.clock.leap(self.position);
        self.send(Cmd::Play { path: path.to_string(), start_at, audio_language: audio_language.to_owned() });
    }

    /// Plays audio stream `stream` of the current container from where playback is now.
    pub fn select_audio_stream(&mut self, stream: usize) {
        self.send(Cmd::AudioStream(stream));
    }

    pub fn pause(&mut self) {
        self.send(Cmd::Pause);
    }

    pub fn resume(&mut self) {
        self.send(Cmd::Resume);
    }

    pub fn stop(&mut self) {
        self.asked.fetch_add(1, Ordering::AcqRel);
        self.sought = false;
        self.clock.set_audio(None);
        self.clock.leap(0.0);
        self.send(Cmd::Stop);
    }

    /// Seek em segundos (o motor responde [`Event::Error`] se não suportar).
    pub fn seek(&mut self, secs: f64) {
        let secs = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
        self.position = secs;
        self.sought = true;
        self.clock.jump(secs);
        self.send(Cmd::Seek(secs));
    }

    /// The file may not be where `play` started it: it was moved since, maybe while it still opened.
    pub fn sought(&self) -> bool {
        self.sought
    }

    /// Ganho linear 0..=1 (a UI converte do slider 0..100).
    pub fn set_volume(&mut self, gain: f32) {
        self.send(Cmd::Volume(gain));
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.send(Cmd::Mute(muted));
    }

    /// Posição agora, do relógio mestre — o pipeline de vídeo usa isto para
    /// escolher o frame (o `PositionHint` de 250 ms é grosso demais).
    pub fn position_now(&self) -> f64 {
        self.clock.position()
    }

    /// Drena os eventos do motor, atualizando o estado espelhado na UI. Os que ainda são do arquivo anterior ficam fora.
    pub fn poll(&mut self) -> Vec<Event> {
        let mut out = Vec::new();
        let asked = self.asked.load(Ordering::Acquire);
        loop {
            match self.ev.try_recv() {
                Ok(Sent { of, .. }) if of.is_some_and(|of| of != asked) => {}
                // Of the place before the last seek.
                Ok(Sent { leap, event: Event::PositionHint { .. } | Event::SeekFailed { .. }, .. }) if leap != self.clock.last_leap() => {}
                Ok(Sent { event: ev, .. }) => {
                    match &ev {
                        Event::DurationKnown(d) => self.duration = *d,
                        Event::PositionHint { position, duration } => {
                            self.position = *position;
                            if *duration > 0.0 {
                                self.duration = *duration;
                            }
                        }
                        Event::State(t) => self.transport = *t,
                        Event::TrackEnded | Event::TrackFailed => {
                            self.transport = Transport::Stopped;
                            self.position = 0.0;
                        }
                        Event::Error(_) | Event::VideoOpened(_) | Event::AudioTracks { .. } => {}
                        Event::SeekFailed { position } => self.position = *position,
                    }
                    out.push(ev);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    // Thread do motor morreu sem passar por um catch_unwind:
                    // vira erro visível uma única vez (não deixa a UI
                    // "tocando" sem áudio e sem evento).
                    if self.cmd.take().is_some() {
                        self.transport = Transport::Stopped;
                        self.position = 0.0;
                        out.push(Event::Error(EngineError::EngineStopped("engine thread ended".into())));
                    }
                    break;
                }
            }
        }
        out
    }
}

// ── thread do motor ──────────────────────────────────────────────────────

/// What is left to do of the commands that came while the engine was busy (opening a file, or getting to a point of it):
/// nothing before the last file asked for, and of each kind only the last. A key held down asks for thirty seeks a
/// second, and each may take longer than that.
fn gather<A>(queue: Vec<(A, Cmd)>) -> Vec<(A, Cmd)> {
    let file = queue.iter().rposition(|(_, cmd)| matches!(cmd, Cmd::Play { .. } | Cmd::Stop)).unwrap_or(0);
    let mut later = [false; 6];
    let mut left: Vec<_> = queue
        .into_iter()
        .enumerate()
        .rev()
        .filter(|(at, (_, cmd))| {
            // The second says that it is of the sound output, whatever the file.
            let (kind, stays) = match cmd {
                Cmd::Play { .. } | Cmd::Stop => (0, false),
                Cmd::Pause | Cmd::Resume => (1, false),
                Cmd::Seek(_) => (2, false),
                Cmd::AudioStream(_) => (3, false),
                Cmd::Volume(_) => (4, true),
                Cmd::Mute(_) => (5, true),
            };
            (stays || *at >= file) && !std::mem::replace(&mut later[kind], true)
        })
        .map(|(_, cmd)| cmd)
        .collect();
    left.reverse();
    left
}

/// PCM já convertido para stereo na taxa do device, esperando espaço no ring.
#[derive(Default)]
struct Pending {
    data: Vec<f32>,
    /// Cursor em frames.
    pos: usize,
}

impl Pending {
    fn reset(&mut self) {
        self.data.clear();
        self.pos = 0;
    }

    fn done(&self) -> bool {
        self.pos >= self.data.len() / 2
    }

    fn rest(&self) -> &[f32] {
        self.data.get(self.pos * 2..).unwrap_or(&[])
    }
}

/// Faixa de áudio aberta: decoder (fonte) + resampler quando a taxa difere.
struct AudioPart {
    source: Box<dyn decoder::AudioSource>,
    resampler: Option<LinearResampler>,
}

impl AudioPart {
    fn new(source: Box<dyn decoder::AudioSource>, device_rate: u32) -> Self {
        let src_rate = source.sample_rate();
        let resampler = (src_rate != device_rate && src_rate > 0).then(|| LinearResampler::new(src_rate, device_rate));
        Self { source, resampler }
    }

    fn seek(&mut self, secs: f64) -> decoder::Seeked {
        let outcome = match catch_unwind(AssertUnwindSafe(|| self.source.seek(secs))) {
            Ok(outcome) => outcome,
            Err(_) => {
                // Pânico dentro do seek: pior caso, volta ao começo.
                let position = match catch_unwind(AssertUnwindSafe(|| self.source.seek(0.0))) {
                    Ok(outcome) => outcome.position,
                    Err(_) => 0.0,
                };
                decoder::Seeked { position, warning: Some("decoder panicked while seeking".into()) }
            }
        };
        // Qualquer reposicionamento invalida a interpolação do resampler.
        if let Some(r) = &mut self.resampler {
            r.reset();
        }
        outcome
    }
}

/// Faixa aberta. `audio = None` = vídeo mudo (o relógio vira o de parede).
struct Track {
    path: String,
    duration: Option<f64>,
    audio: Option<AudioPart>,
    /// The opened container (to reopen another of its audio streams); `None` for audio-only files.
    media: Option<filmcraft_media::SharedSource>,
    audio_tracks: Vec<AudioTrackInfo>,
    /// Of a file with a picture: tells the window whether the sound is heard ([`VideoPipeline::heard`]).
    picture: Option<Arc<AtomicBool>>,
}

impl Track {
    fn seek(&mut self, secs: f64) -> decoder::Seeked {
        match self.audio.as_mut() {
            Some(a) => a.seek(secs),
            // Vídeo mudo: o seek é do pipeline (UI) + relógio de parede.
            None => decoder::Seeked { position: if secs.is_finite() { secs.max(0.0) } else { 0.0 }, warning: None },
        }
    }
}

/// Relógio de parede: usado só quando a faixa não tem áudio.
#[derive(Default)]
struct WallClock {
    base: f64,
    started: Option<Instant>,
}

impl WallClock {
    fn playing(base: f64) -> Self {
        Self { base, started: Some(Instant::now()) }
    }

    fn position(&self) -> f64 {
        self.base + self.started.map(|t| t.elapsed().as_secs_f64()).unwrap_or(0.0)
    }

    fn resume(&mut self) {
        if self.started.is_none() {
            self.started = Some(Instant::now());
        }
    }

    fn pause(&mut self) {
        if let Some(t) = self.started.take() {
            self.base += t.elapsed().as_secs_f64();
        }
    }

    fn seek(&mut self, secs: f64) {
        self.base = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
        if self.started.is_some() {
            self.started = Some(Instant::now());
        }
    }

    fn stop(&mut self) {
        self.base = 0.0;
        self.started = None;
    }
}

/// Resultado de abrir um arquivo (container ou áudio puro).
struct OpenedTrack {
    audio: Option<Box<dyn decoder::AudioSource>>,
    video: Option<VideoPipeline>,
    duration: Option<f64>,
    media: Option<filmcraft_media::SharedSource>,
    audio_tracks: Vec<AudioTrackInfo>,
    /// Stream index of `audio` among `audio_tracks`.
    audio_active: usize,
    /// Why a film with sound plays without it.
    silent: Option<EngineError>,
}

/// Estado mutável da thread do motor (o que o loop toca a cada tick).
struct EngineState {
    session: Option<output::Output>,
    track: Option<Track>,
    pending: Pending,
    transport: Transport,
    wall: WallClock,
    last_hint: Instant,
    /// The ring has all the sound that fits in it, or all that the file still had.
    fed: bool,
    /// [`feed`] stopped for the time it took, with room for more.
    hungry: bool,
}

impl EngineState {
    /// Where the track is, for the engine.
    fn position(&self) -> f64 {
        match (self.track.as_ref(), self.session.as_ref()) {
            (Some(t), Some(s)) if t.audio.is_some() => s.ring.position_secs(),
            _ => self.wall.position(),
        }
    }

    /// How long to wait for a command before looking at the track again (a command is attended to at once).
    fn rest(&self) -> Duration {
        if self.hungry {
            return Duration::ZERO;
        }
        let nothing_to_do = match self.transport {
            Transport::Stopped => true,
            Transport::Paused => self.fed || self.track.as_ref().is_none_or(|track| track.audio.is_none()),
            Transport::Playing => false,
        };
        Duration::from_millis(if nothing_to_do { 120 } else { 10 })
    }
}

fn run(rx: Receiver<(Asked, Cmd)>, mut events: Events, clock: Arc<Clock>, metrics: Arc<Metrics>) {
    let session = match output::start(events.of_no_file()) {
        Ok(o) => Some(o),
        Err(e) => {
            events.send(Event::Error(e));
            None
        }
    };
    let mut st = EngineState {
        session,
        track: None,
        pending: Pending::default(),
        transport: Transport::Stopped,
        wall: WallClock::default(),
        last_hint: Instant::now(),
        fed: false,
        hungry: false,
    };
    let mut came = None;

    loop {
        // Relógio publicado para a UI quando não há áudio (vídeo mudo).
        clock.publish(st.position());

        // Enquanto há faixa aberta, acorda a cada 10 ms para abastecer o ring;
        // parado, ou pausado com o ring cheio, dorme mais (comandos acordam na hora).
        match waiting(&rx, came.take(), st.rest()) {
            Ok(queue) => attend(queue, &mut st, &mut events, &clock, &metrics),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        came = feed(&mut st, &events, &clock, || rx.try_recv().ok());

        if st.last_hint.elapsed() >= Duration::from_millis(250) {
            st.last_hint = Instant::now();
            if let Some(t) = st.track.as_ref() {
                let duration = t.duration.unwrap_or(0.0);
                events.send(Event::PositionHint { position: st.position(), duration });
            }
        }
    }
}

/// The commands there are, `came` first, or waiting up to `rest` for one: all that came while the engine was busy.
fn waiting(rx: &Receiver<(Asked, Cmd)>, came: Option<(Asked, Cmd)>, rest: Duration) -> Result<Vec<(Asked, Cmd)>, RecvTimeoutError> {
    came.map_or_else(|| rx.recv_timeout(rest), Ok).map(|first| std::iter::once(first).chain(rx.try_iter()).collect())
}

/// How long the engine decodes sound before it looks at anything else.
const FEEDS_FOR: Duration = Duration::from_millis(5);

/// Decodes sound until no more fits, or for [`FEEDS_FOR`]: a piece may be shorter than the time the engine sleeps (a WAV at
/// 192 kHz comes in pieces of 6 ms, and Windows makes 15.6 ms of the 10 asked for). A command stops it, and is returned.
fn feed(st: &mut EngineState, events: &Events, clock: &Clock, mut command: impl FnMut() -> Option<(Asked, Cmd)>) -> Option<(Asked, Cmd)> {
    let since = Instant::now();
    st.hungry = false;
    while feed_a_piece(st, events, clock) {
        if let Some(command) = command() {
            return Some(command);
        }
        if since.elapsed() >= FEEDS_FOR {
            st.hungry = true;
            break;
        }
    }
    None
}

/// Decodes one more piece of the sound when there is room for it, and ends the track when all of it was heard. Whether there
/// is room for another.
fn feed_a_piece(st: &mut EngineState, events: &Events, clock: &Clock) -> bool {
    let mut fail: Option<EngineError> = None;
    // Where the sound ended.
    let mut ended = None;
    let mut more = false;
    if let Some(s) = st.session.as_ref()
        && let Some(t) = st.track.as_mut()
        && t.audio.is_some()
    {
        st.fed = false;
        if st.pending.done() {
            match decode_step(t) {
                Ok(Some(chunk)) => fill_pending(t, &mut st.pending, chunk, s.rate),
                Ok(None) => {
                    s.ring.set_eof(true);
                    st.fed = true;
                }
                Err(e) => fail = Some(e),
            }
        }
        if fail.is_none() && !st.pending.done() {
            st.pending.pos += s.ring.push(st.pending.rest());
            st.fed = !st.pending.done();
        }
        more = !st.fed;
        // The end of the place a seek is about to leave is not the end of the track.
        if s.ring.take_ended() {
            // In this order: a seek between the two would have moved the ring, and the track would seem cut short there.
            let at = s.ring.position_secs();
            ended = (!clock.leaping()).then_some(at);
        }
    }

    if let (Some(at), Some(track)) = (ended, st.track.as_ref()) {
        fail = fail.or_else(|| cut_short(track, at));
    }
    fail = fail.and_then(|why| go_on_silent(st, clock, events, why));
    if fail.is_some() || ended.is_some() {
        end_track(st, clock, events, fail);
        return false;
    }
    more
}

/// Does what is left to do of `queue`, and gives the clock back to the engine when nothing else moved it.
fn attend(queue: Vec<(Asked, Cmd)>, st: &mut EngineState, events: &mut Events, clock: &Arc<Clock>, metrics: &Arc<Metrics>) {
    for (asked, cmd) in gather(queue) {
        (events.of, events.leap) = (Some(asked.of), asked.leap);
        handle_command(cmd, st, events, clock, metrics);
        clock.publish(st.position());
        clock.landed(asked.leap);
    }
}

/// Zera faixa/buffer/relógios e marca o transporte como parado.
fn stop_track(st: &mut EngineState, clock: &Clock) {
    // The clock leaves the ring where it is, before the ring goes to zero.
    clock.publish(st.position());
    clock.set_audio(None);
    st.track = None;
    st.pending.reset();
    if let Some(s) = &st.session {
        s.ring.flush(0);
        s.ring.set_paused(true);
    }
    st.wall.stop();
    st.transport = Transport::Stopped;
}

fn handle_command(cmd: Cmd, st: &mut EngineState, events: &Events, clock: &Arc<Clock>, metrics: &Arc<Metrics>) {
    match cmd {
        Cmd::Play { path, start_at, audio_language } => {
            // Troca de faixa: descarta a anterior e o buffer velho.
            st.track = None;
            st.pending.reset();
            clock.set_audio(None);
            if let Some(s) = st.session.as_ref() {
                s.ring.flush(secs_to_frames(start_at, s.rate));
                s.ring.set_paused(true);
            }
            // Device ausente/desconectado desde o arranque: tenta abrir de
            // novo a cada Play (headphone plugado depois entra sem reabrir o
            // app). Sem device um vídeo ainda toca mudo.
            let mut device_error: Option<EngineError> = None;
            if st.session.is_none() {
                match output::start(events.of_no_file()) {
                    Ok(o) => st.session = Some(o),
                    Err(e) => device_error = Some(e),
                }
            }
            let rate = st.session.as_ref().map_or(48_000, |s| s.rate);
            let opened =
                match catch_unwind(AssertUnwindSafe(|| open_track_media(&path, events.wanted(), start_at, rate, &audio_language, metrics, clock))) {
                    Ok(Ok(o)) => o,
                    Ok(Err(e)) => {
                        end_track(st, clock, events, Some(e));
                        return;
                    }
                    Err(_) => {
                        end_track(st, clock, events, Some(EngineError::Open("decoder panicked while opening".into())));
                        return;
                    }
                };
            start_track(st, clock, events, path, start_at, opened, device_error);
        }
        Cmd::Pause => {
            if st.track.is_some() {
                if let Some(s) = st.session.as_ref() {
                    s.ring.set_paused(true);
                }
                st.wall.pause();
                st.transport = Transport::Paused;
                events.send(Event::State(st.transport));
            }
        }
        Cmd::Resume => {
            if st.track.is_some() {
                if let Some(s) = st.session.as_ref() {
                    s.ring.set_paused(false);
                }
                st.wall.resume();
                st.transport = Transport::Playing;
                events.send(Event::State(st.transport));
            }
        }
        Cmd::Stop => {
            stop_track(st, clock);
            events.send(Event::State(st.transport));
        }
        Cmd::Seek(secs) => {
            let outcome = st.track.as_mut().map(|t| t.seek(secs));
            match outcome {
                Some(outcome) => {
                    st.wall.seek(outcome.position);
                    st.pending.reset();
                    if let Some(s) = st.session.as_ref() {
                        s.ring.flush(secs_to_frames(outcome.position, s.rate));
                    }
                    if let Some(detail) = outcome.warning {
                        say!("engine: seek para {secs:.3}s recusado: {detail} (faixa segue em {:.3}s)", outcome.position);
                        // Aviso não-fatal: a playlist NÃO anda e a faixa continua.
                        events.send(Event::SeekFailed { position: outcome.position });
                    }
                }
                None => st.wall.seek(secs),
            }
        }
        Cmd::AudioStream(stream) => switch_audio_stream(st, events, clock, stream),
        Cmd::Volume(gain) => {
            if let Some(s) = st.session.as_ref() {
                s.ring.set_volume(gain);
            }
        }
        Cmd::Mute(muted) => {
            if let Some(s) = st.session.as_ref() {
                s.ring.set_muted(muted);
            }
        }
    }
}

/// Plays what was opened, from `start_at`. `device_error` is why there is no sound output, when there is none.
fn start_track(
    st: &mut EngineState,
    clock: &Clock,
    events: &Events,
    path: String,
    mut start_at: f64,
    opened: OpenedTrack,
    device_error: Option<EngineError>,
) {
    let OpenedTrack { mut audio, video, mut duration, media, audio_tracks, audio_active, silent } = opened;
    if let Some(why) = silent {
        events.send(Event::Error(why));
    }
    // Sem saída de áudio: vídeo continua mudo; só áudio é fatal.
    if audio.is_some() && st.session.is_none() {
        audio = None;
        let e = device_error.unwrap_or_else(|| EngineError::NoDevice("no audio output device".into()));
        if video.is_none() {
            end_track(st, clock, events, Some(e));
            return;
        }
        events.send(Event::Error(e));
    }
    let picture = video.as_ref().map(|pipeline| {
        // The end of a film that nobody hears is that of its picture.
        pipeline.heard.store(audio.is_some(), Ordering::Release);
        pipeline.heard.clone()
    });
    if let Some(p) = video {
        events.send(Event::VideoOpened(p));
    }
    let mut seek_warning: Option<String> = None;
    let rate = st.session.as_ref().map_or(48_000, |s| s.rate);
    let audio = audio.map(|source| {
        let mut part = AudioPart::new(source, rate);
        if start_at > 0.0 {
            // Retomada em ponto salvo: se o alvo não existir mais
            // (arquivo trocado/cortado), toca do último ponto bom
            // e avisa — abrir nunca pode pular a faixa.
            let outcome = part.seek(start_at);
            start_at = outcome.position;
            seek_warning = outcome.warning;
        }
        duration = duration.or_else(|| part.source.duration());
        part
    });
    if let Some(s) = st.session.as_ref() {
        s.ring.flush(secs_to_frames(start_at, s.rate));
        s.ring.set_paused(false);
        if audio.is_some() {
            clock.set_audio(Some(s.ring.clone()));
        }
    }
    if audio.is_some() && audio_tracks.len() > 1 {
        events.send(Event::AudioTracks { path: path.clone(), tracks: audio_tracks.clone(), active: audio_active });
    }
    st.track = Some(Track { path, duration, audio, media, audio_tracks, picture });
    st.wall = WallClock::playing(start_at);
    st.transport = Transport::Playing;
    events.send(Event::DurationKnown(duration.unwrap_or(0.0)));
    events.send(Event::State(st.transport));
    if let Some(detail) = seek_warning {
        say!("engine: seek inicial recusado: {detail} (começando em {start_at:.3}s)");
        events.send(Event::SeekFailed { position: start_at });
    }
}

/// The sound of a film turned out, half way, to be in a format the player has no decoder for: the film goes on without
/// it, from where it is, and the window says why. Any other failure, or with no picture, is given back.
fn go_on_silent(st: &mut EngineState, clock: &Clock, events: &Events, why: EngineError) -> Option<EngineError> {
    let at = st.position();
    let Some((track, heard)) = st.track.as_mut().and_then(|track| track.picture.clone().map(|heard| (track, heard))) else { return Some(why) };
    if why.kind() != ErrorKind::UnsupportedSound {
        return Some(why);
    }
    say!("engine: {why}");
    track.audio = None;
    heard.store(false, Ordering::Release);
    st.pending.reset();
    // The clock leaves the ring before the ring goes to zero.
    clock.publish(at);
    clock.set_audio(None);
    if let Some(s) = &st.session {
        s.ring.flush(0);
        s.ring.set_paused(true);
    }
    st.wall = WallClock { base: at, started: st.transport.is_playing().then(Instant::now) };
    events.send(Event::Error(why));
    None
}

/// Reopens the current container's audio on `stream`, at the position playing now. The video pipeline
/// is not touched (it follows the clock), so the picture does not stall; a stream that will not open
/// leaves the current one playing.
fn switch_audio_stream(st: &mut EngineState, events: &Events, clock: &Arc<Clock>, stream: usize) {
    let Some(session) = st.session.as_ref() else { return };
    let rate = session.rate;
    let Some(track) = st.track.as_mut() else { return };
    let (Some(media), Some(_)) = (track.media.clone(), track.audio.as_ref()) else { return };
    if stream >= track.audio_tracks.len() {
        return;
    }
    let position = clock.position();
    let duration = track.duration.unwrap_or(0.0);
    let source = match catch_unwind(AssertUnwindSafe(|| video::MediaAudio::open(media, stream, rate, duration))) {
        Ok(Ok(source)) => source,
        Ok(Err(e)) => {
            say!("engine: faixa de áudio {stream}: {e}");
            events.send(Event::Error(e));
            return;
        }
        Err(_) => {
            say!("engine: faixa de áudio {stream}: decoder panicked while opening");
            return;
        }
    };
    let mut part = AudioPart::new(source, rate);
    let outcome = part.seek(position);
    track.audio = Some(part);
    st.pending.reset();
    clock.turn(&session.ring, outcome.position);
    say!("engine: faixa de áudio {}/{} em {:.3}s", stream + 1, track.audio_tracks.len(), outcome.position);
    events.send(Event::AudioTracks { path: track.path.clone(), tracks: track.audio_tracks.clone(), active: stream });
}

/// The sound ended at `position`, well before the length the file declares: a download or a copy that stopped half way.
/// All there was has been heard, and the file has not been played to its end.
fn cut_short(track: &Track, position: f64) -> Option<EngineError> {
    let declared = track.audio.as_ref()?.source.declared()?;
    // The end of a file is seldom exact: encoder padding, a tag counted as sound.
    let slack = (declared * 0.01).max(2.0);
    (position < declared - slack).then(|| EngineError::Decode(format!("{}: it ends at {position:.1} s of {declared:.1}", track.path)))
}

/// The track is over: it played to its end or, with `why`, it can't go on. The UI goes to the next one.
fn end_track(st: &mut EngineState, clock: &Clock, events: &Events, why: Option<EngineError>) {
    stop_track(st, clock);
    let over = if why.is_some() { Event::TrackFailed } else { Event::TrackEnded };
    if let Some(e) = why {
        events.send(Event::Error(e));
    }
    events.send(Event::State(st.transport));
    events.send(over);
}

/// Abre o arquivo pelo melhor backend: container de vídeo pelo hub do FilmCraft
/// (vídeo + áudio de uma vez); arquivo de áudio pela fase 2 (symphonia/Opus).
fn open_track_media(
    path: &str,
    wanted: Wanted,
    start_at: f64,
    rate: u32,
    audio_language: &str,
    metrics: &Arc<Metrics>,
    clock: &Arc<Clock>,
) -> Result<OpenedTrack, EngineError> {
    let file = video::open_file(path, wanted)?;
    formats::open(path, &file, |reader| open_with(reader, path, &file, start_at, rate, audio_language, metrics, clock))
}

#[allow(clippy::too_many_arguments)]
fn open_with(
    reader: formats::Reader,
    path: &str,
    file: &MediaFile,
    start_at: f64,
    rate: u32,
    audio_language: &str,
    metrics: &Arc<Metrics>,
    clock: &Arc<Clock>,
) -> Result<OpenedTrack, EngineError> {
    if reader == formats::Reader::Container {
        let source = video::open_media(path, file)?;
        let info = source.info();
        let duration = info.duration.seconds();
        let audio_tracks = audio_tracks::from_media(info);
        let (sound, silent) = open_sound(&source, &audio_tracks, audio_language, rate, duration)?;
        let has_audio = sound.is_some();
        if !has_audio && info.video.is_none() {
            return Err(EngineError::Unsupported(format!("{path}: no track this player can play")));
        }
        metrics.set_track(TrackInfo::from_media(info));
        let video = match VideoInfo::from_media(info) {
            Some(v) => {
                if v.width > video::MAX_DIMENSION || v.height > video::MAX_DIMENSION {
                    return Err(EngineError::TooLarge(format!("{}×{}", v.width, v.height)));
                }
                Some(video::spawn(&source, v, has_audio, start_at, metrics.clone(), clock.clone())?)
            }
            None => None,
        };
        let (audio, audio_active) = sound.map_or((None, 0), |(audio, active)| (Some(audio), active));
        Ok(OpenedTrack { audio, video, duration: (duration > 0.0).then_some(duration), media: Some(source), audio_tracks, audio_active, silent })
    } else {
        let source = decoder::open(path, file)?;
        let duration = source.duration();
        metrics.set_track(TrackInfo {
            container: formats::extension(path),
            video_codec: None,
            audio_codec: Some(source.codec().to_owned()),
            pixel_format: None,
            width: 0,
            height: 0,
            fps: 0.0,
            duration: duration.unwrap_or(0.0),
            bitrate: crate::metrics::estimate_bitrate(Some(file.len()), duration.unwrap_or(0.0)),
            file_size: Some(file.len()),
        });
        Ok(OpenedTrack { audio: Some(source), video: None, duration, media: None, audio_tracks: Vec::new(), audio_active: 0, silent: None })
    }
}

type Sound = (Box<dyn decoder::AudioSource>, usize);

/// The sound of a container: the track in `language`, or another one when there is no decoder for that. A film whose sound
/// has none (DTS) plays all the same, with the reason.
fn open_sound(
    source: &filmcraft_media::SharedSource,
    tracks: &[AudioTrackInfo],
    language: &str,
    rate: u32,
    duration: f64,
) -> Result<(Option<Sound>, Option<EngineError>), EngineError> {
    let mut silent = None;
    let first = audio_tracks::choose(tracks, language);
    for stream in std::iter::once(first).chain((0..tracks.len()).filter(|n| *n != first)).take(tracks.len()) {
        match video::MediaAudio::open(source.clone(), stream, rate, duration) {
            Ok(sound) => return Ok((Some((sound, stream)), None)),
            Err(why @ EngineError::UnsupportedSound(_)) => {
                say!("engine: faixa de áudio {stream}: {why}");
                silent = silent.or(Some(why));
            }
            Err(e) => return Err(e),
        }
    }
    Ok((None, silent))
}

fn decode_step(track: &mut Track) -> Result<Option<decoder::Chunk>, EngineError> {
    let Some(part) = track.audio.as_mut() else { return Ok(None) };
    match catch_unwind(AssertUnwindSafe(|| part.source.next_chunk())) {
        Ok(Ok(chunk)) => Ok(chunk),
        Ok(Err(decoder::NoSound::Unsupported(why))) => Err(EngineError::UnsupportedSound(format!("{}: {why}", track.path))),
        Ok(Err(decoder::NoSound::Broken(why))) => Err(EngineError::Decode(format!("{}: {why}", track.path))),
        Err(_) => Err(EngineError::Decode(format!("{}: decoder panicked", track.path))),
    }
}

fn fill_pending(track: &mut Track, pending: &mut Pending, chunk: decoder::Chunk, device_rate: u32) {
    let stereo = chunk.layout.to_stereo(&chunk.samples);
    pending.reset();
    if chunk.rate == 0 || chunk.rate == device_rate {
        pending.data = stereo;
        return;
    }
    let Some(part) = track.audio.as_mut() else { return };
    let rs = part.resampler.get_or_insert_with(|| LinearResampler::new(chunk.rate, device_rate));
    rs.process(&stereo, &mut pending.data);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fonte que recusa alvos além de 10 s e informa a posição restaurada.
    struct FakeSource;

    impl decoder::AudioSource for FakeSource {
        fn next_chunk(&mut self) -> Result<Option<decoder::Chunk>, decoder::NoSound> {
            Ok(None)
        }

        fn seek(&mut self, secs: f64) -> decoder::Seeked {
            if secs > 10.0 {
                decoder::Seeked { position: 3.0, warning: Some("alvo fora do arquivo".into()) }
            } else {
                decoder::Seeked { position: secs, warning: None }
            }
        }

        fn duration(&self) -> Option<f64> {
            Some(10.0)
        }

        fn sample_rate(&self) -> u32 {
            44_100
        }

        fn declared(&self) -> Option<f64> {
            Some(10.0)
        }
    }

    /// A file that was cut is not a file that was played to its end: it keeps the position, and the window says so.
    #[test]
    fn a_file_cut_short_has_not_ended() {
        let track = state_with_fake_track().track.expect("a track");
        assert!(matches!(cut_short(&track, 5.0), Some(EngineError::Decode(_))));
        assert!(cut_short(&track, 9.9).is_none());
        assert!(cut_short(&track, 8.5).is_none(), "a little less than declared is common");
        let silent = Track { audio: None, ..track };
        assert!(cut_short(&silent, 5.0).is_none());
    }

    fn events() -> (Events, Receiver<Sent>) {
        let (tx, rx) = channel();
        (Events { tx, of: None, leap: 0, last: Arc::default() }, rx)
    }

    fn state_with_fake_track() -> EngineState {
        EngineState {
            session: None,
            track: Some(Track {
                path: "faixa.mp3".into(),
                duration: Some(10.0),
                audio: Some(AudioPart { source: Box::new(FakeSource), resampler: None }),
                media: None,
                audio_tracks: Vec::new(),
                picture: None,
            }),
            pending: Pending::default(),
            transport: Transport::Playing,
            wall: WallClock::playing(0.0),
            last_hint: Instant::now(),
            fed: false,
            hungry: false,
        }
    }

    /// The picture of a film with sound, as it opens.
    fn picture() -> VideoPipeline {
        let info = VideoInfo { width: 2, height: 2, fps: 25.0, duration: 10.0, par: (1, 1), hdr_peak_nits: None };
        VideoPipeline::scripted(info, true).0
    }

    /// With no sound output the film waited for the end of a sound that nobody played: it never ended.
    #[test]
    fn without_a_sound_output_the_end_is_that_of_the_picture() {
        let clock = Clock::default();
        for with_picture in [true, false] {
            let (events, rx) = events();
            let mut st = EngineState { track: None, transport: Transport::Stopped, ..state_with_fake_track() };
            let opened = OpenedTrack {
                audio: Some(Box::new(FakeSource)),
                video: with_picture.then(picture),
                duration: Some(10.0),
                media: None,
                audio_tracks: Vec::new(),
                audio_active: 0,
                silent: None,
            };
            start_track(&mut st, &clock, &events, "a film".into(), 0.0, opened, None);
            drop(events);
            let said: Vec<Event> = rx.try_iter().map(|sent| sent.event).collect();
            assert!(said.iter().any(|event| matches!(event, Event::Error(EngineError::NoDevice(_)))), "{said:?}");
            let heard: Vec<bool> = said
                .iter()
                .filter_map(|event| match event {
                    Event::VideoOpened(pipeline) => Some(pipeline.has_audio()),
                    _ => None,
                })
                .collect();
            assert_eq!(heard, if with_picture { vec![false] } else { vec![] });
            assert_eq!(st.transport.is_playing(), with_picture);
            assert_eq!(matches!(said.last(), Some(Event::TrackFailed)), !with_picture, "{said:?}");
        }
    }

    /// The first packet of a DTS track comes well after the picture starts: only then is it known that nothing decodes it.
    #[test]
    fn a_film_goes_on_when_its_sound_turns_out_to_have_no_decoder() {
        struct Late;
        impl decoder::AudioSource for Late {
            fn next_chunk(&mut self) -> Result<Option<decoder::Chunk>, decoder::NoSound> {
                Err(decoder::NoSound::Unsupported("DTS audio".into()))
            }
            fn seek(&mut self, secs: f64) -> decoder::Seeked {
                decoder::Seeked { position: secs, warning: None }
            }
            fn duration(&self) -> Option<f64> {
                None
            }
            fn sample_rate(&self) -> u32 {
                48_000
            }
        }
        let clock = Clock::default();
        for (playing, with_picture) in [(true, true), (false, true), (true, false)] {
            let (events, rx) = events();
            let pipeline = picture();
            let mut st = state_with_fake_track();
            st.transport = if playing { Transport::Playing } else { Transport::Paused };
            let track = st.track.as_mut().expect("a track");
            track.audio = Some(AudioPart { source: Box::new(Late), resampler: None });
            track.picture = with_picture.then(|| pipeline.heard.clone());
            st.wall = WallClock { base: 7.0, started: None };
            let why = decode_step(st.track.as_mut().expect("a track")).err().expect("no decoder");
            assert_eq!(why.kind(), ErrorKind::UnsupportedSound);
            let left = go_on_silent(&mut st, &clock, &events, why);
            drop(events);
            let said: Vec<Event> = rx.try_iter().map(|sent| sent.event).collect();
            if !with_picture {
                assert!(left.is_some() && said.is_empty(), "{said:?}");
                continue;
            }
            assert!(left.is_none() && !pipeline.has_audio());
            assert!(matches!(said[..], [Event::Error(EngineError::UnsupportedSound(_))]), "{said:?}");
            assert!(st.track.as_ref().is_some_and(|track| track.audio.is_none()));
            assert!((7.0..8.0).contains(&st.position()) && (7.0..8.0).contains(&clock.position()));
            assert_eq!(st.wall.started.is_some(), playing);
        }
        // What is only damaged is not that.
        let (events, _rx) = events();
        let mut st = state_with_fake_track();
        st.track.iter_mut().for_each(|track| track.picture = Some(picture().heard.clone()));
        assert!(go_on_silent(&mut st, &clock, &events, EngineError::Decode("a test".into())).is_some());
        assert!(st.track.is_some_and(|track| track.audio.is_some()));
    }

    /// Paused, with all the sound that fits already decoded, there is nothing to look at a hundred times a second.
    #[test]
    fn a_paused_track_lets_the_thread_rest() {
        let rest = |transport, fed| EngineState { transport, fed, ..state_with_fake_track() }.rest().as_millis();
        assert_eq!((rest(Transport::Playing, true), rest(Transport::Playing, false)), (10, 10));
        assert_eq!((rest(Transport::Paused, false), rest(Transport::Paused, true)), (10, 120));
        assert_eq!(rest(Transport::Stopped, false), 120);
        let mut silent = EngineState { transport: Transport::Paused, ..state_with_fake_track() };
        silent.track.iter_mut().for_each(|track| track.audio = None);
        assert_eq!(silent.rest().as_millis(), 120, "a film with no sound has only the clock, and it stopped");
    }

    /// Regressão do MP3 que pulava faixa: um seek recusado vira
    /// `SeekFailed` (aviso) e **nunca** `TrackEnded`; o relógio volta para a
    /// posição restaurada.
    #[test]
    fn seek_recusado_vira_aviso_e_nao_fim_de_faixa() {
        let (events, rx) = events();
        let clock = Arc::new(Clock::default());
        let metrics = Arc::new(Metrics::new());
        let mut st = state_with_fake_track();

        handle_command(Cmd::Seek(1.0e12), &mut st, &events, &clock, &metrics);
        drop(events);

        let said: Vec<Event> = rx.try_iter().map(|sent| sent.event).collect();
        let warned = said.iter().any(|ev| matches!(ev, Event::SeekFailed { position } if (*position - 3.0).abs() < 1e-9));
        let ended = said.iter().any(|ev| matches!(ev, Event::TrackEnded));
        let failed = said.iter().any(|ev| matches!(ev, Event::Error(_)));
        assert!(warned, "seek recusado não gerou SeekFailed");
        assert!(!ended, "seek recusado gerou TrackEnded (pula a playlist)");
        assert!(!failed, "seek recusado virou erro fatal");
        assert!((st.wall.position() - 3.0).abs() < 0.1, "relógio não voltou: {}", st.wall.position());
    }

    /// A disk that is gone halfway, or a file that doesn't open, is not the end of the track.
    #[test]
    fn a_track_that_failed_has_not_ended() {
        let clock = Arc::new(Clock::default());
        for (why, failed) in [(Some(EngineError::Decode("the disk is gone".into())), true), (None, false)] {
            let (events, rx) = events();
            let mut st = state_with_fake_track();
            end_track(&mut st, &clock, &events, why);
            drop(events);
            let said: Vec<Event> = rx.try_iter().map(|sent| sent.event).collect();
            assert!(st.track.is_none());
            assert_eq!(matches!(said.first(), Some(Event::Error(_))), failed, "{said:?}");
            assert_eq!(matches!(said.last(), Some(Event::TrackFailed)), failed, "{said:?}");
            assert_eq!(matches!(said.last(), Some(Event::TrackEnded)), !failed, "{said:?}");
            assert!(said.iter().any(|event| matches!(event, Event::State(Transport::Stopped))), "{said:?}");
        }
        let (events, rx) = events();
        let play = Cmd::Play {
            path: crate::scratch::folder("no-file").join("gone.mp3").display().to_string(),
            start_at: 0.0,
            audio_language: String::new(),
        };
        handle_command(play, &mut state_with_fake_track(), &events, &clock, &Arc::new(Metrics::new()));
        drop(events);
        let said: Vec<Event> = rx.try_iter().map(|sent| sent.event).collect();
        assert!(matches!(said[..], [Event::Error(_), Event::State(Transport::Stopped), Event::TrackFailed]), "{said:?}");
    }

    /// The next file is chosen before the engine is done with the first: of the first, nothing is heard, and the sound
    /// output, which is of neither, still is.
    #[test]
    fn what_is_said_of_the_previous_file_is_left_out() {
        let (mut engine, says) = PlayerEngine::scripted();
        engine.play("a.mkv", 0.0, "");
        engine.play("b.mkv", 40.0, "");
        says(1, Event::DurationKnown(100.0));
        says(1, Event::State(Transport::Playing));
        says(1, Event::PositionHint { position: 99.0, duration: 100.0 });
        says(1, Event::SeekFailed { position: 9.0 });
        says(1, Event::Error(EngineError::Open("a.mkv".into())));
        says(1, Event::TrackFailed);
        says(1, Event::TrackEnded);
        assert!(engine.poll().is_empty());
        assert_eq!((engine.position, engine.duration, engine.transport), (40.0, 0.0, Transport::Stopped));
        says(2, Event::DurationKnown(200.0));
        assert!(matches!(engine.poll()[..], [Event::DurationKnown(200.0)]));
        engine.stop();
        says(2, Event::State(Transport::Playing));
        says(3, Event::State(Transport::Stopped));
        assert!(matches!(engine.poll()[..], [Event::State(Transport::Stopped)]));
        let output = Events { tx: channel().0, of: Some(1), leap: 0, last: Arc::default() }.of_no_file();
        assert!(output.of.is_none());
    }

    /// Between a seek and the engine's turn to do it, what the engine publishes is the place of before. The video read it:
    /// after a jump back it ran ahead to that place, and stood there until the sound came.
    #[test]
    fn the_clock_is_where_it_was_moved_until_the_engine_gets_there() {
        let (mut events, _rx) = events();
        let (clock, metrics) = (Arc::new(Clock::default()), Arc::new(Metrics::new()));
        let mut st = state_with_fake_track();
        clock.publish(95.0);
        clock.jump(9.0);
        clock.publish(95.1);
        assert_eq!(clock.position(), 9.0);
        clock.jump(4.0);
        // Of the first jump, and a command that came before the second.
        attend(
            vec![(Asked { of: 1, leap: 1 }, Cmd::Seek(9.0)), (Asked { of: 1, leap: 1 }, Cmd::Volume(0.5))],
            &mut st,
            &mut events,
            &clock,
            &metrics,
        );
        assert_eq!(clock.position(), 4.0);
        assert!(clock.leaping());
        attend(vec![(Asked { of: 1, leap: 2 }, Cmd::Seek(4.0))], &mut st, &mut events, &clock, &metrics);
        assert!(!clock.leaping());
        assert!((clock.position() - 4.0).abs() < 0.5, "{}", clock.position());
        clock.publish(6.0);
        assert_eq!(clock.position(), 6.0, "it is the engine's again");
    }

    /// The same when another file is chosen: its picture opened with the clock still at the end of the one before.
    #[test]
    fn a_file_starts_with_its_own_clock() {
        let (mut engine, _) = PlayerEngine::wired();
        engine.clock.publish(3000.0);
        engine.play("b.mkv", 40.0, "");
        engine.clock.publish(3000.1);
        assert_eq!(engine.position_now(), 40.0);
        engine.stop();
        engine.clock.publish(40.1);
        assert_eq!(engine.position_now(), 0.0);
    }

    /// The engine refuses a seek, or says where it is, after the person asked for another place.
    #[test]
    fn what_is_said_of_the_place_before_is_left_out() {
        let (mut engine, says) = PlayerEngine::wired();
        engine.play("a.mkv", 0.0, "");
        assert!(!engine.sought());
        engine.seek(500.0);
        let of_the_first = Events { of: Some(1), leap: engine.clock.last_leap(), ..says };
        engine.seek(60.0);
        assert!(engine.sought());
        of_the_first.send(Event::SeekFailed { position: 3.0 });
        of_the_first.send(Event::PositionHint { position: 3.0, duration: 100.0 });
        assert!(engine.poll().is_empty());
        assert_eq!(engine.position, 60.0);
        Events { leap: engine.clock.last_leap(), ..of_the_first }.send(Event::SeekFailed { position: 3.0 });
        assert!(matches!(engine.poll()[..], [Event::SeekFailed { .. }]));
        engine.play("b.mkv", 0.0, "");
        assert!(!engine.sought());
    }

    /// A film of which the player has no decoder for the sounds in `unknown`, whose first packet comes at sample `from`:
    /// before it there is silence, and nothing to decode.
    struct Sounds {
        info: filmcraft_media::MediaInfo,
        unknown: Vec<usize>,
        from: i64,
    }

    impl filmcraft_media::MediaSource for Sounds {
        fn info(&self) -> &filmcraft_media::MediaInfo {
            &self.info
        }

        fn video_frame(&self, _: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
            Err(filmcraft_media::MediaError::NoStream("video"))
        }

        fn audio(&self, start: i64, frames: usize, rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            self.audio_stream(0, start, frames, rate)
        }

        fn audio_stream(&self, stream: usize, start: i64, frames: usize, rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            if self.unknown.contains(&stream) && start + frames as i64 > self.from {
                return Err(filmcraft_media::MediaError::Unsupported("DTS audio".into()));
            }
            Ok(filmcraft_frame::AudioBuffer::silence(rate, 2, frames))
        }
    }

    /// The film was given up at its first sound: it plays with another track, or with none.
    #[test]
    fn a_film_whose_sound_has_no_decoder_still_opens() {
        let stream = filmcraft_media::AudioStreamInfo {
            label: Default::default(),
            sample_rate: 48_000,
            channels: 2,
            codec: "DTS".into(),
            bits_per_sample: None,
        };
        // With the picture, 80 ms after it, and long after it.
        for (from, unknown, plays, tells) in [
            (0, vec![], Some(0), false),
            (0, vec![0], Some(1), false),
            (0, vec![0, 1], None, true),
            (3840, vec![0], Some(1), false),
            (3840, vec![0, 1], None, true),
            (240_000, vec![0, 1], Some(0), false),
        ] {
            let info = filmcraft_media::MediaInfo {
                name: "film".into(),
                kind: filmcraft_media::MediaKind::Movie,
                duration: filmcraft_time::Tick::from_seconds_f64(10.0),
                video: None,
                audio_streams: vec![stream.clone(), stream.clone()],
                container: "a test".into(),
                start_timecode: None,
                file_size: None,
            };
            let tracks = audio_tracks::from_media(&info);
            let source: filmcraft_media::SharedSource = Arc::new(Sounds { info, unknown, from });
            let (sound, silent) = open_sound(&source, &tracks, "", 48_000, 10.0).expect("it opens");
            assert_eq!(sound.as_ref().map(|(_, stream)| *stream), plays);
            if from > 48_000 {
                let mut sound = sound.expect("a sound").0;
                let why = loop {
                    match sound.next_chunk() {
                        Ok(chunk) => assert!(chunk.is_some(), "it did not get there"),
                        Err(why) => break why,
                    }
                };
                assert!(matches!(why, decoder::NoSound::Unsupported(_)), "{why}");
            }
            assert_eq!(silent.is_some_and(|why| why.kind() == ErrorKind::UnsupportedSound), tells);
        }
    }

    /// What piled up while the engine was busy, by kind and number.
    fn left(queue: Vec<Cmd>) -> Vec<String> {
        let numbered = queue.into_iter().enumerate().map(|(n, cmd)| (n as u64, cmd)).collect();
        gather(numbered)
            .into_iter()
            .map(|(n, cmd)| {
                let kind = match cmd {
                    Cmd::Play { path, .. } => path,
                    Cmd::Stop => "stop".into(),
                    Cmd::Pause => "pause".into(),
                    Cmd::Resume => "resume".into(),
                    Cmd::Seek(secs) => format!("seek {secs}"),
                    Cmd::AudioStream(stream) => format!("stream {stream}"),
                    Cmd::Volume(gain) => format!("volume {gain}"),
                    Cmd::Mute(muted) => format!("mute {muted}"),
                };
                format!("{n}: {kind}")
            })
            .collect()
    }

    /// The arrow held down, or N pressed ten times, while a slow file opens.
    #[test]
    fn a_burst_is_one_command() {
        let play = |path: &str| Cmd::Play { path: path.into(), start_at: 0.0, audio_language: String::new() };
        assert_eq!(left((0..30).map(|n| Cmd::Seek(f64::from(n) * 5.0)).collect()), ["29: seek 145"]);
        assert_eq!(left((0..10).map(|n| play(&format!("{n}.mp4"))).collect()), ["9: 9.mp4"]);
        assert_eq!(
            left(vec![play("a"), Cmd::Seek(9.0), Cmd::Pause, Cmd::Volume(0.5), Cmd::Mute(true), play("b")]),
            ["3: volume 0.5", "4: mute true", "5: b"]
        );
        assert_eq!(left(vec![play("a"), Cmd::Seek(9.0), Cmd::Stop]), ["2: stop"]);
        let of_the_file = vec![play("a"), Cmd::Pause, Cmd::Seek(1.0), Cmd::AudioStream(1), Cmd::Resume, Cmd::Seek(2.0), Cmd::AudioStream(0)];
        assert_eq!(left(of_the_file), ["0: a", "4: resume", "5: seek 2", "6: stream 0"]);
        assert!(left(Vec::new()).is_empty());
    }

    /// They are all taken at once: one at a time, each would be done.
    #[test]
    fn what_piled_up_is_taken_together() {
        let (tx, rx) = channel();
        assert!(matches!(waiting(&rx, None, Duration::ZERO), Err(RecvTimeoutError::Timeout)));
        for n in 0..30 {
            tx.send((Asked { of: 1, leap: n }, Cmd::Seek(n as f64))).expect("the engine is there");
        }
        let came = rx.try_recv().ok();
        let queue = waiting(&rx, came, Duration::ZERO).expect("there are commands");
        assert!(queue.iter().map(|(asked, _)| asked.leap).eq(0..30), "in the order they came");
        drop(tx);
        assert!(matches!(waiting(&rx, None, Duration::ZERO), Err(RecvTimeoutError::Disconnected)));
    }

    /// A WAV at 192 kHz: pieces of 1152 samples, 6 ms, each taking `cost` to decode.
    struct ShortPieces {
        cost: Duration,
        decoded: Arc<AtomicU64>,
    }

    impl decoder::AudioSource for ShortPieces {
        fn next_chunk(&mut self) -> Result<Option<decoder::Chunk>, decoder::NoSound> {
            std::thread::sleep(self.cost);
            self.decoded.fetch_add(1, Ordering::Relaxed);
            Ok(Some(decoder::Chunk { rate: 192_000, layout: channels::Layout::unknown(2), samples: vec![0.5; 1152 * 2] }))
        }
        fn seek(&mut self, _: f64) -> decoder::Seeked {
            decoder::Seeked { position: 0.0, warning: None }
        }
        fn duration(&self) -> Option<f64> {
            None
        }
        fn sample_rate(&self) -> u32 {
            192_000
        }
    }

    fn state_with_short_pieces(cost: Duration) -> (EngineState, Arc<SampleRing>, Arc<AtomicU64>) {
        let (ring, decoded) = (Arc::new(SampleRing::new(192_000, 192_000)), Arc::new(AtomicU64::new(0)));
        ring.set_paused(false);
        let mut st = state_with_fake_track();
        st.session = Some(output::Output { ring: ring.clone(), rate: 192_000 });
        let source: Box<dyn decoder::AudioSource> = Box::new(ShortPieces { cost, decoded: decoded.clone() });
        st.track.as_mut().expect("a track").audio = Some(AudioPart { source, resampler: None });
        (st, ring, decoded)
    }

    /// The engine sleeps 15.6 ms at a time on Windows, and the pieces have 6: the sound never runs out.
    #[test]
    fn short_pieces_keep_up_with_the_sound() {
        let (mut st, ring, _) = state_with_short_pieces(Duration::ZERO);
        let (events, _rx) = events();
        // What is heard in 15.6 ms.
        let mut out = [0.0; 2 * 2995];
        let heard: usize = (0..640)
            .map(|_| {
                // Stopped by the time it took, the engine does not sleep.
                while {
                    assert!(feed(&mut st, &events, &Clock::default(), || None).is_none());
                    st.hungry
                } {}
                ring.fill(&mut out)
            })
            .sum();
        assert_eq!(heard, 640 * 2995, "of the 10 s");
    }

    /// Sound at 48 kHz whose every sample says which it is, in pieces of 10 ms.
    struct Numbered {
        next: usize,
        frames: usize,
    }

    /// What frame `n` of [`Numbered`] has, in both channels.
    fn number(n: usize) -> f32 {
        (n + 1) as f32 / 1_048_576.0
    }

    impl decoder::AudioSource for Numbered {
        fn next_chunk(&mut self) -> Result<Option<decoder::Chunk>, decoder::NoSound> {
            let until = (self.next + 480).min(self.frames);
            let samples: Vec<f32> = (self.next..until).flat_map(|n| [number(n); 2]).collect();
            self.next = until;
            Ok((!samples.is_empty()).then(|| decoder::Chunk { rate: 48_000, layout: channels::Layout::unknown(2), samples }))
        }
        fn seek(&mut self, secs: f64) -> decoder::Seeked {
            self.next = (secs * 48_000.0).round() as usize;
            decoder::Seeked { position: secs, warning: None }
        }
        fn duration(&self) -> Option<f64> {
            Some(self.frames as f64 / 48_000.0)
        }
        fn sample_rate(&self) -> u32 {
            48_000
        }
    }

    /// A numbered sound of so many seconds as it starts, with a sound output that already played something else.
    fn state_with_numbered(secs: f64, clock: &Clock, events: &Events) -> (EngineState, Arc<SampleRing>) {
        let ring = Arc::new(SampleRing::new(48_000, 48_000));
        ring.set_paused(false);
        ring.push(&[-1.0; 2 * 9_600]);
        ring.fill(&mut [0.0; 2 * 480]);
        let session = Some(output::Output { ring: ring.clone(), rate: 48_000 });
        let mut st = EngineState { session, track: None, ..state_with_fake_track() };
        let frames = (secs * 48_000.0) as usize;
        let opened = OpenedTrack {
            audio: Some(Box::new(Numbered { next: 0, frames })),
            video: None,
            duration: Some(secs),
            media: None,
            audio_tracks: Vec::new(),
            audio_active: 0,
            silent: None,
        };
        start_track(&mut st, clock, events, "numbered".into(), 0.0, opened, None);
        (st, ring)
    }

    /// Decodes until no more fits.
    fn feed_all(st: &mut EngineState, events: &Events, clock: &Clock) {
        loop {
            assert!(feed(st, events, clock, || None).is_none());
            if !st.hungry {
                return;
            }
        }
    }

    /// The ring is full before the sound output takes the first sample: what is heard is the start of the track, and that of
    /// the place of each seek, and the clock says so.
    #[test]
    fn what_is_heard_first_is_where_the_clock_is() {
        let (events, _rx) = events();
        let (clock, metrics) = (Arc::new(Clock::default()), Arc::new(Metrics::new()));
        let (mut st, ring) = state_with_numbered(20.0, &clock, &events);
        let mut out = [0.0; 2 * 480];
        for at in [0, 10, 3, 3, 15] {
            if at > 0 {
                clock.jump(f64::from(at));
                // The sound output may come before the engine sees the command, or not.
                if at % 2 == 1 {
                    ring.fill(&mut out);
                }
                handle_command(Cmd::Seek(f64::from(at)), &mut st, &events, &clock, &metrics);
                clock.landed(clock.last_leap());
            }
            feed_all(&mut st, &events, &clock);
            assert_eq!(clock.position(), f64::from(at));
            for piece in 0..3 {
                assert_eq!(ring.fill(&mut out), 480);
                let first = at as usize * 48_000 + piece * 480;
                assert_eq!((out[0], out[959]), (number(first), number(first + 479)), "piece {piece} from {at} s");
                assert!((clock.position() - (first + 480) as f64 / 48_000.0).abs() < 1e-9, "{}", clock.position());
            }
        }
    }

    /// Whoever reads the clock while the engine leaves the sound never gets the start of the track.
    #[test]
    fn the_clock_does_not_go_to_zero_when_the_sound_leaves() {
        for ends in [false, true] {
            let clock = Clock::default();
            let ring = Arc::new(SampleRing::new(48_000, 64));
            ring.flush(48_000 * 7);
            clock.set_audio(Some(ring.clone()));
            std::thread::scope(|threads| {
                // Somebody is reading the clock: the engine can't take the ring from it yet.
                let reading = clock.now();
                threads.spawn(|| {
                    let (events, _rx) = events();
                    let pipeline = picture();
                    let mut st = state_with_fake_track();
                    st.session = Some(output::Output { ring: ring.clone(), rate: 48_000 });
                    st.track.as_mut().expect("a track").picture = Some(pipeline.heard.clone());
                    if ends {
                        end_track(&mut st, &clock, &events, None);
                    } else {
                        assert!(go_on_silent(&mut st, &clock, &events, EngineError::UnsupportedSound("DTS".into())).is_none());
                    }
                });
                // It says where it is just before it needs the clock.
                let deadline = Instant::now() + Duration::from_secs(20);
                while f64::from_bits(clock.wall.load(Ordering::Acquire)) != 7.0 {
                    assert!(Instant::now() < deadline, "it never says where it is");
                    std::thread::yield_now();
                }
                assert_eq!(ring.position_secs(), 7.0, "the ring of the clock moved (the track ends: {ends})");
                drop(reading);
            });
            assert_eq!(clock.position(), 7.0);
        }
    }

    /// The three threads for real: the window seeks, the engine gets there, fills the ring and changes the track of the
    /// sound, and the sound output takes it.
    #[test]
    fn the_clock_and_the_sound_hold_between_threads() {
        const LEN: usize = 2_000;
        const RING: usize = 256;
        const ROUNDS: usize = 300;
        let start_of = |round: usize| (round * 7 % 11 + 1) * 10_000;
        let frame = |secs: f64| (secs * 48_000.0).round() as usize;
        let shared = Arc::new(SampleRing::new(48_000, RING));
        shared.set_paused(false);
        let clock = Clock::default();
        clock.set_audio(Some(shared.clone()));
        let (ring, clock, over) = (&*shared, &clock, &AtomicBool::new(false));
        let (tx, rx) = channel::<(u64, usize)>();
        let (heard, wrong) = std::thread::scope(|threads| {
            let output = threads.spawn(move || {
                let (mut heard, mut out) = (Vec::new(), [0.0; 2 * 16]);
                while !over.load(Ordering::Acquire) {
                    let n = ring.fill(&mut out);
                    heard.extend(out[..2 * n].iter().step_by(2).map(|sample| *sample as usize));
                    std::thread::yield_now();
                }
                heard
            });
            threads.spawn(move || {
                let mut came = rx.recv().ok();
                while let Some((leap, round)) = came {
                    ring.flush(start_of(round) as u64);
                    clock.landed(leap);
                    let (mut next, mut changed) = (0, false);
                    came = loop {
                        match rx.try_recv() {
                            Ok(command) => break Some(command),
                            Err(TryRecvError::Disconnected) => break None,
                            Err(TryRecvError::Empty) => {}
                        }
                        if next >= LEN / 2 && !changed {
                            changed = true;
                            let at = clock.position();
                            // Unless the window has just gone to another place.
                            if let Some(heard) = frame(at).checked_sub(start_of(round)).filter(|heard| *heard <= LEN) {
                                clock.turn(ring, at);
                                next = heard;
                            }
                        }
                        let piece: Vec<f32> = (next..(next + 40).min(LEN)).flat_map(|n| [(round * LEN + n) as f32; 2]).collect();
                        next += ring.push(&piece);
                        std::thread::yield_now();
                    };
                }
            });
            // Only so that a failure doesn't hang.
            let deadline = Instant::now() + Duration::from_secs(120);
            let mut wrong = None;
            'rounds: for round in 0..ROUNDS {
                let start = start_of(round);
                clock.jump(start as f64 / 48_000.0);
                if tx.send((clock.last_leap(), round)).is_err() {
                    break;
                }
                let enough = start + if round % 2 == 0 { 100 } else { LEN - 400 };
                let mut last = start;
                while last < enough {
                    let at = frame(clock.position());
                    // What was in the ring when the track of the sound changed is heard again, and no more than that.
                    if at < start || at > start + LEN || at + RING < last || Instant::now() > deadline {
                        wrong = Some((round, start, last, at));
                        break 'rounds;
                    }
                    last = last.max(at);
                    std::thread::yield_now();
                }
            }
            drop(tx);
            over.store(true, Ordering::Release);
            (output.join().expect("the sound output"), wrong)
        });
        assert_eq!(wrong, None, "round, its start, the last place seen and this one");
        let mut before = None;
        for sample in heard {
            let (round, n) = (sample / LEN, sample % LEN);
            if before != Some(round) {
                assert_eq!((round, n), (before.map_or(0, |before| before + 1), 0), "each place is heard from its first sample");
                before = Some(round);
            }
        }
        assert_eq!(before, Some(ROUNDS - 1));
    }

    /// All of it was decoded before the sound output came: it is heard whole, and ends once.
    #[test]
    fn a_very_short_sound_is_heard_whole() {
        let (events, rx) = events();
        let clock = Clock::default();
        let (mut st, ring) = state_with_numbered(0.3, &clock, &events);
        let (mut heard, mut out) = (Vec::new(), [0.0; 2 * 480]);
        for _ in 0..60 {
            feed_all(&mut st, &events, &clock);
            let n = ring.fill(&mut out);
            heard.extend(out[..n * 2].iter().step_by(2).copied());
        }
        assert!(heard.iter().copied().eq((0..14_400).map(number)), "{} frames of 14400", heard.len());
        drop(events);
        assert_eq!(rx.try_iter().filter(|sent| matches!(sent.event, Event::TrackEnded)).count(), 1);
    }

    /// The person seeks when the last of the sound has just been heard, and the engine has yet to see the command: the track
    /// goes on from there, and the playlist does not.
    #[test]
    fn a_seek_at_the_very_end_is_not_the_end() {
        for seeks in [true, false] {
            let (events, rx) = events();
            let clock = Clock::default();
            let (mut st, ring) = state_with_numbered(0.1, &clock, &events);
            feed_all(&mut st, &events, &clock);
            assert_eq!(ring.fill(&mut [0.0; 2 * 9_600]), 4_800);
            if seeks {
                clock.leap(0.02);
            }
            feed_all(&mut st, &events, &clock);
            assert_eq!(st.track.is_some(), seeks);
            drop(events);
            assert_eq!(rx.try_iter().any(|sent| matches!(sent.event, Event::TrackEnded | Event::TrackFailed)), !seeks);
        }
    }

    /// With room for a second of sound, a command waits for one piece and not for all of them.
    #[test]
    fn a_command_does_not_wait_for_the_sound_to_be_decoded() {
        let (mut st, _ring, decoded) = state_with_short_pieces(Duration::ZERO);
        let (events, _rx) = events();
        let mut calls = 0;
        let mut command = || {
            calls += 1;
            (calls == 3).then_some((Asked { of: 1, leap: 7 }, Cmd::Pause))
        };
        let came = loop {
            let came = feed(&mut st, &events, &Clock::default(), &mut command);
            // Stopped by the time it took: this thread may have lost its turn.
            if came.is_some() || !st.hungry {
                break came;
            }
        };
        assert!(matches!(came, Some((Asked { of: 1, leap: 7 }, Cmd::Pause))));
        assert_eq!(decoded.load(Ordering::Relaxed), 3);
    }

    /// Nor does the rest of what the engine does, however slow the decoder: it comes back at once for what was left.
    #[test]
    fn the_sound_is_decoded_for_a_short_while_at_a_time() {
        let (mut st, _ring, decoded) = state_with_short_pieces(FEEDS_FOR);
        let (events, _rx) = events();
        assert!(feed(&mut st, &events, &Clock::default(), || None).is_none());
        assert_eq!(decoded.load(Ordering::Relaxed), 1);
        assert_eq!(st.rest(), Duration::ZERO);
        // With all that fits, it sleeps.
        let (mut st, _ring, _) = state_with_short_pieces(Duration::ZERO);
        while !st.fed {
            assert!(feed(&mut st, &events, &Clock::default(), || None).is_none());
        }
        assert_eq!(st.rest(), Duration::from_millis(10));
    }

    /// What the player makes of a file with these bytes, by the readers it has.
    fn opened(name: &str, bytes: &[u8]) -> Result<OpenedTrack, ErrorKind> {
        let path = crate::scratch::folder("opened").join(name);
        std::fs::write(&path, bytes).expect("a file");
        let path = path.to_string_lossy();
        let (metrics, clock) = (Arc::new(Metrics::new()), Arc::new(Clock::default()));
        open_track_media(&path, Wanted::default(), 0.0, 48_000, "", &metrics, &clock).map_err(|e| e.kind())
    }

    /// MPEG audio with no tag: 40 frames of silence at 128 kbps.
    fn mpeg_audio() -> Vec<u8> {
        let mut frame = vec![0; 417];
        frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
        frame.repeat(40)
    }

    /// The start of a film was lost: its sound is not looked for in what is left, where the video looks like some.
    #[test]
    fn a_film_with_no_start_is_not_opened_as_sound() {
        let damaged = [vec![0; 70_000], mpeg_audio()].concat();
        for name in ["a.mkv", "a.mp4", "a.mpg", "a.ts"] {
            assert!(opened(name, &damaged).is_err(), "{name}");
        }
        // A sound with the name of a film plays.
        for name in ["a.mp4", "a.mkv", "a.mp3"] {
            assert!(opened(name, &mpeg_audio()).is_ok_and(|track| track.audio.is_some() && track.video.is_none()), "{name}");
        }
    }

    /// Packets of a transport stream, 188 bytes each, on the PID that comes with them.
    fn transport_stream(packets: &[(u16, &[u8])]) -> Vec<u8> {
        let packet = |(pid, payload): &(u16, &[u8])| {
            let mut packet = vec![0x47, 0x40 | (pid >> 8) as u8, *pid as u8, 0x10];
            packet.extend_from_slice(payload);
            packet.resize(188, 0xFF);
            packet
        };
        packets.iter().flat_map(packet).collect()
    }

    /// A file that was cut or lost its start is damaged; one in a format the player lacks is whole. The message says which.
    #[test]
    fn a_damaged_file_is_not_a_format_that_is_missing() {
        let zeroed = vec![0; 70_000];
        for name in ["a.mp3", "a.aac", "a.flac", "a.wav", "a.m4a", "a.opus", "a.mkv", "a.mp4", "a.ts"] {
            assert_eq!(opened(name, &zeroed).err(), Some(ErrorKind::Open), "{name}");
        }
        // A Matroska with no track yet, and a transport stream that says what it has and has none of it.
        let mkv = b"\x1A\x45\xDF\xA3\x8B\x42\x82\x88matroska\x18\x53\x80\x67\x01\xFF\xFF\xFF\xFF\xFF\xFF\xFF\x16\x54\xAE\x6B\x80";
        assert_eq!(opened("cut.mkv", mkv).err(), Some(ErrorKind::Open));
        let pat = b"\0\0\xB0\x0D\0\x01\xC1\0\0\0\x01\xE1\0\0\0\0\0";
        let pmt = b"\0\x02\xB0\x12\0\x01\xC1\0\0\xE1\x01\xF0\0\x9F\xE1\x01\xF0\0\0\0\0\0";
        let tables = [(0, &pat[..]), (0x100, &pmt[..])];
        assert_eq!(opened("cut.ts", &transport_stream(&tables.repeat(4))).err(), Some(ErrorKind::Open));
        // With pictures or sound in it, of a kind that nobody here knows, it is whole.
        let data = (0x101, &b"\0\0\x01\xBD\0\x20\x80\x80\x05\x21\0\x01\0\x01some data"[..]);
        assert_eq!(opened("whole.ts", &transport_stream(&[tables[0], tables[1], data].repeat(4))).err(), Some(ErrorKind::Unsupported));
    }

    /// A WAV has its size where TrueHD has its mark: that of 41 s in the quality of a CD is the same.
    #[test]
    fn a_wav_of_any_size_is_a_wav() {
        let mut wav = decoder::tests::wav_pcm16();
        wav[4..8].copy_from_slice(&[0xF8, 0x72, 0x6F, 0x00]);
        assert!(opened("a.wav", &wav).is_ok_and(|track| track.audio.is_some()));
    }

    /// AC-3, DTS, TrueHD and ASF have a mark, and are told by it before the sound reader finds MPEG audio in the middle of them.
    #[test]
    fn a_format_that_is_missing_is_told_by_its_mark() {
        let marks: [&[u8]; 6] = [
            &[0x0B, 0x77, 0x11, 0xE1, 0x1E, 0x40],
            &[0x0B, 0x77, 0x01, 0xFF, 0x3F, 0x86],
            &[0x7F, 0xFE, 0x80, 0x01, 0xFC, 0x3C],
            &[0xFE, 0x7F, 0x01, 0x80, 0x3C, 0xFC],
            &[0x22, 0x38, 0x44, 0x67, 0xF8, 0x72, 0x6F, 0xBA],
            &[0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11],
        ];
        for mark in marks {
            let file = [mark, &[0; 500], &mpeg_audio()].concat();
            for name in ["a.ac3", "a.mp3", "a.mkv", "a"] {
                assert_eq!(opened(name, &file).err(), Some(ErrorKind::Unsupported), "{mark:x?} as {name}");
            }
        }
    }

    /// The sound of a file that declares 10 s, heard to the last sample there is of it.
    #[test]
    fn a_sound_that_stops_half_way_fails_and_a_whole_one_ends() {
        struct Seconds(usize);
        impl decoder::AudioSource for Seconds {
            fn next_chunk(&mut self) -> Result<Option<decoder::Chunk>, decoder::NoSound> {
                let Some(left) = self.0.checked_sub(1) else { return Ok(None) };
                self.0 = left;
                Ok(Some(decoder::Chunk { rate: 8_000, layout: channels::Layout::unknown(2), samples: vec![0.0; 16_000] }))
            }
            fn seek(&mut self, _: f64) -> decoder::Seeked {
                decoder::Seeked { position: 0.0, warning: None }
            }
            fn duration(&self) -> Option<f64> {
                Some(10.0)
            }
            fn sample_rate(&self) -> u32 {
                8_000
            }
            fn declared(&self) -> Option<f64> {
                Some(10.0)
            }
        }
        for (seconds, whole) in [(4, false), (10, true)] {
            let (events, rx) = events();
            let ring = Arc::new(SampleRing::new(8_000, 8_000));
            ring.set_paused(false);
            let mut st = state_with_fake_track();
            st.session = Some(output::Output { ring: ring.clone(), rate: 8_000 });
            st.track.iter_mut().for_each(|track| track.audio = Some(AudioPart { source: Box::new(Seconds(seconds)), resampler: None }));
            let mut out = [0.0; 1_600];
            for _ in 0..1_000 {
                assert!(feed(&mut st, &events, &Clock::default(), || None).is_none());
                ring.fill(&mut out);
            }
            drop(events);
            let said: Vec<Event> = rx.try_iter().map(|sent| sent.event).collect();
            assert_eq!(matches!(said.last(), Some(Event::TrackEnded)), whole, "{seconds} s: {said:?}");
            assert_eq!(matches!(said.last(), Some(Event::TrackFailed)), !whole, "{seconds} s: {said:?}");
        }
    }

    /// A file that is no longer the last one asked for is left half way, and nothing of it is opened.
    #[test]
    fn a_file_nobody_waits_for_is_not_opened() {
        let path = crate::scratch::folder("not-waited").join("silence.wav");
        std::fs::write(&path, decoder::tests::wav_pcm16()).unwrap();
        let path = path.display().to_string();
        let open = |last: u64| {
            let (tx, _rx) = channel();
            let events = Events { tx, of: Some(1), leap: 0, last: Arc::new(AtomicU64::new(last)) };
            open_track_media(&path, events.wanted(), 0.0, 48_000, "", &Arc::new(Metrics::new()), &Arc::new(Clock::default())).map(|_| ())
        };
        assert!(open(1).is_ok());
        assert!(matches!(open(2), Err(EngineError::Open(_))));
    }

    /// The same with the real thread: two files that don't open, one after the other.
    #[test]
    fn the_thread_says_which_file_it_speaks_of() {
        let mut engine = PlayerEngine::new(Arc::new(Metrics::new()));
        let folder = crate::scratch::folder("two-files");
        for name in ["a.mp3", "b.mp3"] {
            engine.play(&folder.join(name).display().to_string(), 0.0, "");
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut said = Vec::new();
        while !said.iter().any(|event| matches!(event, Event::TrackFailed)) {
            assert!(Instant::now() < deadline, "{said:?}");
            std::thread::sleep(Duration::from_millis(5));
            said.extend(engine.poll());
        }
        // The first is the output's: a test has none.
        let of_files: Vec<&Event> = said.iter().filter(|event| !matches!(event, Event::Error(EngineError::NoDevice(_)))).collect();
        assert!(matches!(of_files[..], [Event::Error(_), Event::State(Transport::Stopped), Event::TrackFailed]), "{said:?}");
    }
}
