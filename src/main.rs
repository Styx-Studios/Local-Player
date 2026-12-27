//! Local Player - player de mídia 100% local e offline em Rust puro.
//!
//! O app: casca egui/eframe da suíte (playlist de arquivo/pasta, drag-and-drop, "abrir com", tema, idiomas,
//! paleta de comandos e autoupdate), motor de áudio (`engine/`, relógio mestre = áudio), vídeo (demux/decode
//! pelo hub do FilmCraft em thread própria, frame escolhido por PTS e pintado numa textura wgpu com shader
//! YUV→RGB, `video/`) e legendas externas e embutidas SRT/WebVTT/ASS/tx3g (`subtitle/`) desenhadas pela egui
//! sobre o vídeo.
//!
//! "Nada pesado na UI thread": listagem de pasta e os decoders (áudio e vídeo)
//! rodam em threads próprias e falam com a UI por canais; a UI só sobe o frame
//! devido para a GPU.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

/// Writes a line to stderr, for whoever started the app from a prompt. Never `eprintln!`, which panics when the write
/// fails (the reader of a pipe is gone): on the thread of the window that would take the app down and leave the file of
/// the control token behind, and on the engine's it would stop the sound.
macro_rules! say {
    ($($what:tt)*) => {{
        let _ = std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("{}\n", format_args!($($what)*)));
    }};
}

mod automation;
mod cli;
mod engine;
mod files;
mod i18n;
mod icons;
mod live;
mod metrics;
mod pickers;
mod prefs;
mod queue;
mod resume;
mod session_log;
mod shell;
mod store;
mod subtitle;
mod system;
mod theme;
mod video;
mod workarea;
mod writer;

#[cfg(test)]
mod scratch;
#[cfg(test)]
mod ui_tests;

use std::collections::{HashSet, VecDeque};
use std::ffi::OsString;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use craft_platform::graphics::{FailureText, Launch, OpenGlProbe};
use craft_update::updater::{Action, Updater};
use eframe::egui;
use i18n::{tr, tr_fmt};
use prefs::Prefs;
use store::Store;

const APP_ID: &str = "local-player-rs";
const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Entrada do app na suíte (craft_update): o updater só baixa release deste
/// repositório. O `publisher` casa com o `Manufacturer` do MSI (o updater
/// confere os dois pra reconhecer a instalação).
static APP: craft_update::App = craft_update::App {
    id: "local-player-rs",
    name: "Local Player",
    tagline: "Media player",
    repo: "Styx-Studios/Local-Player",
    former_repos: &[],
    former_ids: &[],
    // A cópia instalada antes do rename registra "Local Player RS": o updater a reconhece pelo
    // nome antigo até o MSI novo renomear a inscrição, sem desinstalar nada.
    former_names: &["Local Player RS"],
    icon_png: Some(ICON_PNG),
    accent: None,
    developer: "Styx Studios",
    publisher: "Local Player RS contributors",
};

/// Ícone da janela (além do .exe cunhado no build.rs — Windows pega os
/// dois; AppImage/desktop só vendo com o PNG do pacote).
const ICON_PNG: &[u8] = include_bytes!("../icons/icon.png");

/// Extensões aceitas na playlist (o filtro do diálogo, do drag-drop e dos args).
const MEDIA_EXTS: &[&str] =
    &["mp4", "m4v", "mov", "mkv", "webm", "mp3", "flac", "opus", "ogg", "wav", "m4a", "aac", "aif", "aiff", "ts", "mpg", "mpeg"];

fn is_media(p: &std::path::Path) -> bool {
    p.extension().and_then(|x| x.to_str()).map(|x| MEDIA_EXTS.contains(&x.to_ascii_lowercase().as_str())).unwrap_or(false)
}

/// How long a file takes to open before the window says that it is doing it.
const OPENING_SHOWS: Duration = Duration::from_millis(400);

fn is_ts(p: &std::path::Path) -> bool {
    p.extension().is_some_and(|x| x.eq_ignore_ascii_case("ts"))
}

/// What goes into the playlist, whatever way it comes. A `.ts` is looked into: it may be a source file (TypeScript).
fn is_playable(p: &std::path::Path) -> bool {
    is_media(p) && (!is_ts(p) || engine::is_transport_stream(p))
}

/// What there was in a folder, or among the files the person chose.
#[derive(Default)]
struct Found {
    files: Vec<String>,
    /// The first of the files chosen that is not in `files`.
    left_out: Option<LeftOut>,
    /// The first of `files` starts, if nothing else was chosen meanwhile.
    open: bool,
}

/// Why a file that the person chose does not go into the playlist.
enum LeftOut {
    /// The playlist, its file and the engine take names as text, and its name isn't.
    NotText,
    /// The player does not play it.
    Unknown(String),
}

/// What the playlist takes of the files that the person chose. Of several, what is no film but goes with one (a
/// subtitle, a file with no extension) is left out with no word; of one alone, the person is waiting for something.
fn chosen(paths: &[std::path::PathBuf], open: bool) -> Found {
    let mut found = Found { open, ..Found::default() };
    for p in paths {
        if is_playable(p) {
            match p.to_str() {
                Some(p) => found.files.push(p.to_owned()),
                None => found.left_out = Some(LeftOut::NotText),
            }
        } else if found.left_out.is_none() && (paths.len() == 1 || p.extension().is_some() && !subtitle::is_subtitle(p)) && !p.is_dir() {
            found.left_out = Some(LeftOut::Unknown(file_name(&p.to_string_lossy())));
        }
    }
    found
}

fn main() -> ExitCode {
    // First of all. Windows: `Launch` may start a copy of this program just to see whether the OpenGL
    // driver loads; in that copy this ends the process. Whatever came before would run in the copy too.
    let opengl = craft_platform::graphics::answer_opengl_probe();

    // The control token's variable leaves the environment before anything else, in every mode (the
    // update helper's too), so no process the app starts (the system's opener, the updater's helper, the
    // file picker, the decoders' libraries) inherits it; its value goes on by hand: to the window's
    // channel and to `mcp --connect`.
    let token_variable = match automation::control::channel_name() {
        Ok(name) => {
            let value = std::env::var_os(name.env_var());
            // SAFETY: this is the only thread of the process, so no other reads or writes the
            // environment. No static of this program starts one, and the only thing before this, the
            // probe, starts one only in the copy, where it ends the process and never returns.
            unsafe { std::env::remove_var(name.env_var()) };
            value
        }
        // A constant name: never refused (the channel would then refuse to open, saying why).
        Err(_) => None,
    };

    // "Abrir com" do Windows manda os caminhos como args (pode ser mais de um).
    // Never `args`, que derruba o app num nome que não é texto válido.
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();

    // Windows: o helper de update é uma CÓPIA deste programa iniciada com
    // `--finish-update` (craft_update). Roda ANTES de tudo — o helper espera
    // o app sair e instala por conta própria.
    #[cfg(windows)]
    if let Some(result) = craft_update::self_update::finish(&APP, &args) {
        return ExitCode::from(u8::from(result.is_err()));
    }

    // Teto do cache de frames do fork ANTES de qualquer faixa abrir (o fork lê
    // a configuração na criação do cache).
    engine::configure_frame_cache();

    // Limite do pool de decode (LOCALPLAYER_DECODE_THREADS) ANTES de qualquer
    // faixa abrir: o pool do rayon nasce na primeira decodificação.
    engine::configure_decode_threads();

    // hwdec como primeira opção ANTES de qualquer mídia abrir (o hub tenta os
    // decoders registrados primeiro; --probe/--bench também passam por aqui).
    say!("hwdec: {}", system::register_hardware_decoders());

    // Agent-native: `mcp`, `run` e `commands` saem antes do CLI de diagnóstico e da
    // janela. O `--control PORT` e as raízes de automação saem dos args aqui.
    if let Some(code) = automation::cli::run(&args, token_variable.clone()) {
        return ExitCode::from(code);
    }
    // `--help` e `--version` respondem mesmo com um erro no resto da linha.
    if let Some(code) = cli::run_info(&args) {
        return ExitCode::from(code);
    }
    let launch = match automation::launch::parse(&args) {
        Ok(launch) => launch,
        Err(e) => return refuse(&e, 2),
    };
    let roots = match automation::launch::roots(&launch.roots) {
        Ok(roots) => roots,
        Err(e) => return refuse(&e, 2),
    };
    // Diagnóstico sem janela: --probe, --bench e o erro de uma opção desconhecida saem aqui.
    let files = match cli::run(&launch.args, &launch.files) {
        Ok(files) => files,
        Err(code) => return ExitCode::from(code),
    };

    // The control channel (agents, scripts). It listens on loopback before the window, so a taken
    // port or a token that cannot be set up fails here and not in the middle of use; after every
    // path that needs no window (the update helper, the agent-native and diagnostic command lines,
    // the argument mistakes). The token: `--control-token`, else the variable taken above, else a
    // generated one written for the port. The `Control` goes with `creator` to the app's state; its
    // drop on the way out, whether a window opened or not, stops the channel and removes the token
    // file (no `std::process::exit` follows: the process only leaves by returning from `main`).
    let control = match launch.control.map(|port| automation::control::Control::start(port, launch.token, token_variable)) {
        None => None,
        Some(Ok(control)) => {
            say!("local-player-rs: control channel on 127.0.0.1:{}", control.port());
            // Where the token is, never the token itself.
            match control.token_file() {
                Some(file) => say!("local-player-rs: control token in {}", file.display()),
                None => say!("local-player-rs: control token chosen with --control-token or LOCALPLAYER_CONTROL_TOKEN"),
            }
            Some(control)
        }
        Some(Err(e)) => return refuse(&e, 1),
    };

    // Contadores permanentes: motor, decode de vídeo e UI compartilham o mesmo
    // `Arc<Metrics>` (overlay da tecla D e CSV de LOCALPLAYER_STATS).
    let metrics = Arc::new(metrics::Metrics::recording(system::stats_file()));

    let folder = system::settings_folder();
    let store = Store::open(folder.join("config.json"));

    let mut viewport = egui::ViewportBuilder::default()
        .with_title(APP.name)
        .with_inner_size([480.0, 600.0])
        // A barra de controles (tempo, busca, volume) foi desenhada para 480: abaixo disso o tempo cobre o volume.
        .with_min_inner_size([480.0, 360.0]);
    // Ícone da janela (o .exe já cunha o mesmo no build.rs — Resources).
    if let Some(icon) = load_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = with_16_bit_textures(eframe::NativeOptions { viewport, ..Default::default() });
    let launch_window = opening(opengl, store.saved(), &folder, control.is_some());
    launch_window.run_to_exit_code(options, creator(Start { folder, store, args: files, metrics, control, roots }))
}

/// Says why no window opens, for the exit code `code`.
fn refuse(why: &str, code: u8) -> ExitCode {
    say!("local-player-rs: {why}");
    ExitCode::from(code)
}

/// The window's device takes 16-bit textures (`R16Unorm`) whenever its adapter has them: 10-bit video keeps its
/// precision on them, and `VideoGpu` uses 8-bit ones where they are missing. Asked of each adapter in turn, whatever
/// the start, and never of one that doesn't have it, which would refuse the device and the window with it.
fn with_16_bit_textures(mut options: eframe::NativeOptions) -> eframe::NativeOptions {
    use eframe::egui_wgpu::WgpuSetup;
    use eframe::wgpu::Features;
    if let WgpuSetup::CreateNew(create) = &mut options.wgpu_options.wgpu_setup {
        let base = Arc::clone(&create.device_descriptor);
        create.device_descriptor = Arc::new(move |adapter| {
            let mut descriptor = base(adapter);
            descriptor.required_features |= adapter.features() & Features::TEXTURE_FORMAT_16BIT_NORM;
            descriptor
        });
    }
    options
}

/// How the window opens. On Windows: never Vulkan, OpenGL only where DirectX 12 has no usable GPU and its driver
/// loads in a copy of the app, and a second start when the first finds no graphics. When nothing opens, a message
/// says so, in the language of the settings: this sets it, for the interface as well. With a control channel a
/// program opened the app, and the message goes to stderr. The record of the start's graphics goes to `settings`,
/// the app's settings folder.
fn opening(opengl: OpenGlProbe, prefs: &Prefs, settings: &std::path::Path, automated: bool) -> Launch {
    i18n::set_language(&prefs.language);
    // A relative folder (no profile in the environment) would leave the file wherever the app was started from.
    let record = settings.is_absolute().then(|| settings.join("graphics.log"));
    Launch::new(APP_ID)
        .probe_opengl(opengl)
        .automated(automated)
        .record_in(record)
        .failure_text(FailureText::default().translated(|source| i18n::tr_text(source).to_owned()))
}

/// The keys that go a step at a time, and go on while they are held. Any other would undo what it just did.
const KEYS_THAT_REPEAT: [egui::Key; 4] = [egui::Key::ArrowLeft, egui::Key::ArrowRight, egui::Key::Z, egui::Key::X];

/// How long a folder being read holds an update: one that never ends (a disk of the network that is gone) must not hold
/// it for ever.
const LISTING_LIMIT: Duration = Duration::from_secs(2 * 60);

/// A folder being read for the playlist, or files that were chosen being looked at.
struct Listing {
    files: Receiver<Result<Found, String>>,
    since: Instant,
}

/// What the app starts with.
struct Start {
    /// The settings folder: everything the app keeps is in it (`resume.rs`, `prefs.rs`).
    folder: std::path::PathBuf,
    /// `config.json` in it.
    store: prefs::Store,
    /// The files of the command line ("Open with").
    args: Vec<OsString>,
    metrics: Arc<metrics::Metrics>,
    control: Option<automation::control::Control>,
    roots: Option<craft_mcp::automation::Roots>,
}

/// Makes the app, once there is a window for it. It runs once at most, whatever the number of starts; when no window
/// opens it is dropped, and the control channel with it.
fn creator(start: Start) -> eframe::AppCreator<'static> {
    Box::new(move |cc| {
        // O carregador de SVG dos ícones da suíte (craft-icons).
        egui_extras::install_image_loaders(&cc.egui_ctx);
        theme::apply(&cc.egui_ctx, start.store.saved().mode());
        // Linux: a escolha clara/escura do desktop, que o winit não informa.
        craft_desktop_theme::follow(&cc.egui_ctx);
        let mut app = PlayerApp::new(start, cc.wgpu_render_state.as_ref());
        // Check de update no arranque: achou release nova, o prompt do updater abre sozinho
        // (craft_update::dialog), a nao ser que a pessoa o tenha desligado nas Configurações.
        app.check_updates_at_start(&cc.egui_ctx);
        Ok(Box::new(app))
    })
}

/// Decodifica o PNG do ícone pra `IconData` (o `.with_icon` do egui).
fn load_icon() -> Option<egui::IconData> {
    let img = image::load_from_memory(ICON_PNG).ok()?;
    let rgba = img.to_rgba8().into_raw();
    Some(egui::IconData { width: img.width(), height: img.height(), rgba })
}

/// De onde veio a legenda ativa: o tooltip do botão CC e o log de sessão
/// registram a fonte (externa ao lado do vídeo ou faixa do container).
#[derive(Clone, Default, PartialEq)]
enum SubtitleSource {
    #[default]
    None,
    External,
    Embedded {
        language: String,
        codec: String,
    },
}

struct PlayerApp {
    prefs: Prefs,
    /// Onde idioma, tema e a verificação ao abrir são gravados (`config.json`).
    store: prefs::Store,
    playlist: resume::Playlist,
    /// Where the playlist is saved, and its panel's height (`playlist.json`).
    playlist_store: Store<resume::Playlist>,
    /// Arquivo selecionado na playlist.
    idx: Option<usize>,
    /// Nome do arquivo atual (display).
    now: String,
    status: String,
    /// Listagens de "+ pasta" rodando fora da UI thread (read_dir em pasta
    /// de rede/nuvem trava a janela — mesma lentidão do Explorer).
    listings: Vec<Listing>,
    /// Motor de áudio (thread própria; a UI só manda comandos e drena eventos).
    engine: engine::PlayerEngine,
    /// Seletor nativo (async: resposta chega num frame posterior).
    pickers: pickers::Pickers,
    /// Verificação e instalação de atualização (craft_update): check no
    /// arranque/pedido, prompt egui próprio e self-update em thread própria.
    updater: Updater,
    /// "Retome de onde parou" (posição por arquivo, `resume.json`).
    resume: resume::Positions,
    /// Volume do slider (0..100) e mute — persistidos em `player.json`.
    player_store: Store<resume::Prefs>,
    volume: f64,
    muted: bool,
    /// Espelho do estado do motor (eventos): botão play/pause e barra de seek.
    transport: engine::Transport,
    position: f64,
    duration: f64,
    /// Arrastando a barra de seek: o PositionHint do motor não pisa no valor.
    scrubbing: bool,
    scrub_value: f64,
    /// Posição salva capturada ao abrir a faixa. Abrir é sempre do começo;
    /// este é o gatilho do botão "Retomar" (o save do arquivo segue normal).
    resume_at: Option<f64>,
    /// `status` é um aviso (ganha o ícone de alerta em vez de texto puro).
    status_warn: bool,
    /// Falhas seguidas (não gira a playlist pra sempre com arquivos quebrados).
    error_streak: usize,
    /// Throttle do resume.json (grava a cada 5 s de playback, não a cada frame).
    last_resume_save: Instant,
    /// The engine opened the current file: `position` is a place in it. Until then it is only where it was asked to
    /// start, and is not to be remembered.
    opened: bool,
    /// When the engine was asked for a file, until it says that it opened, or that it didn't.
    opening: Option<Instant>,
    /// The window is minimized: there is nobody to show a picture to.
    hidden: bool,
    /// The keys that went down while the player had the keyboard, and are still down.
    keys_held: HashSet<egui::Key>,
    /// The last save failed, and the log already has why.
    save_failed: bool,
    /// Pipeline de vídeo da faixa atual (thread de decode fora da UI).
    video: Option<engine::VideoPipeline>,
    /// Render wgpu do vídeo (YUV→RGB); `None` se o eframe não roda em wgpu.
    video_gpu: Option<video::gpu::VideoGpu>,
    /// Frames decodificados aguardando o PTS (ring pequeno, memória limitada).
    video_frames: VecDeque<video::Frame>,
    /// Já há um frame na GPU (o callback sabe o que pintar).
    video_shown: bool,
    /// Rotação em quartos (R / Shift+R), como no local-player antigo.
    rotation: u8,
    /// Fullscreen via viewport do egui (F).
    fullscreen: bool,
    /// Última interação (mouse/tecla): os controles somem por inatividade.
    last_activity: Instant,
    /// Seek pedido há pouco: repinta uns frames para mostrar o frame parado.
    seek_preview_until: Option<Instant>,
    /// Legenda da faixa atual: arquivo externo (SRT/VTT/ASS ao lado do vídeo)
    /// ou faixa embutida no container; `None` = sem legenda. `Arc` porque a
    /// lista de faixas embutidas (tecla C) compartilha as cues.
    subtitles: Option<Arc<subtitle::Subtitles>>,
    /// Toggle de exibição (tecla S / botão CC); vale entre faixas.
    subtitles_on: bool,
    /// Atraso da legenda em segundos (+ = aparece depois; Z/X ±0,5 s).
    subtitle_delay: f64,
    /// Fonte da legenda ativa (tooltip do CC e log).
    subtitle_source: SubtitleSource,
    /// Faixas embutidas legíveis do arquivo atual (tecla C cicla quando há mais
    /// de uma); vazio quando a legenda ativa é externa ou não há legenda.
    embedded: Vec<subtitle::Embedded>,
    /// Índice da faixa embutida ativa em `embedded`.
    embedded_idx: usize,
    /// The search for the subtitles of this video, in a thread: the folder or the file may be slow, and an MKV is read to
    /// its end.
    subtitles_rx: Option<Receiver<subtitle::Found>>,
    /// The subtitle file the person chose, being read: its name, and what came of it.
    chosen_rx: Option<Receiver<(String, Result<subtitle::Subtitles, String>)>>,
    /// Audio tracks of the current container (empty or one = nothing to choose) and the one playing.
    audio_tracks: Vec<engine::AudioTrackInfo>,
    audio_idx: usize,
    /// The track the user asked the engine for and that it has not confirmed yet.
    audio_requested: Option<usize>,
    /// Language of the audio track the user picked last (persisted in `player.json`).
    audio_language: String,
    /// Contadores de desempenho compartilhados com o motor e a thread de decode.
    metrics: Arc<metrics::Metrics>,
    /// Overlay de estatísticas (tecla D).
    show_stats: bool,
    /// Log automático de sessão/anomalias (sempre ligado; ver `session_log.rs`).
    session: session_log::SessionLog,
    /// PTS do último frame que foi para a tela (detecta stall com fila vazia).
    last_video_pts: f64,
    /// Chrome interno da janela (topo + controles + playlist), em points.
    /// Medido a cada frame com os painéis visíveis: o resize 1:1 do vídeo soma
    /// isso ao tamanho do conteúdo para os pixels do vídeo continuarem pixels
    /// da tela.
    chrome: egui::Vec2,
    /// Resolução (px de exibição) para a qual a janela já foi ajustada. Trocar
    /// de faixa com a MESMA resolução não mexe na janela — um resize manual do
    /// usuário sobrevive à lista de episódios do mesmo tamanho.
    fitted: Option<(u32, u32)>,
    /// Passadas de ajuste ainda devidas (o chrome muda quando a janela muda).
    fit_pending: u8,
    /// Último tamanho interno pedido ao viewport (para não repetir comando).
    fit_target: Option<egui::Vec2>,
    /// Janela de Configurações (idioma, tema, verificação de atualização ao abrir, Sobre) — a engrenagem e a
    /// paleta abrem (`shell.rs`).
    settings_open: bool,
    /// Paleta de comandos da suíte (lupa e Ctrl+K).
    palette: craft_palette::Palette,
    /// "Sair" da paleta: o quadro responde com `ViewportCommand::Close`.
    quit: bool,
    /// A falha do último check de atualização já entrou no log da sessão (com as Configurações abertas o
    /// resultado fica lá, e o log não pode repetir a linha a cada quadro).
    update_failure_logged: bool,
    /// O canal de controle do `--control PORT` (agentes e scripts), quando o app foi iniciado com ele.
    control: Option<automation::control::Control>,
    /// As raízes de automação dadas com `--control` (nenhuma: nada é confinado).
    roots: Option<craft_mcp::automation::Roots>,
}

impl PlayerApp {
    /// Quem tem as pastas é `folder` e o `system.rs`: nada aqui alcança o sistema por conta própria.
    fn new(start: Start, render_state: Option<&eframe::egui_wgpu::RenderState>) -> Self {
        let Start { folder, store, args, metrics, control, roots } = start;
        let playlist_store = resume::playlist(&folder);
        let playlist = playlist_store.saved().clone();

        // Volume/mute persistem entre sessões e valem já no primeiro play.
        let player_store = resume::prefs(&folder);
        let saved = player_store.saved().clone();
        let volume = saved.volume;
        let mut engine = system::engine(metrics.clone());
        engine.set_volume((volume / 100.0) as f32);
        engine.set_muted(saved.muted);

        let mut app = Self {
            prefs: store.saved().clone(),
            store,
            playlist,
            playlist_store,
            idx: None,
            now: String::new(),
            status: String::new(),
            listings: Vec::new(),
            pickers: pickers::Pickers::default(),
            engine,
            updater: system::updater(),
            resume: resume::Positions::open(&folder),
            player_store,
            volume,
            muted: saved.muted,
            audio_tracks: Vec::new(),
            audio_idx: 0,
            audio_requested: None,
            audio_language: saved.audio_language,
            transport: engine::Transport::Stopped,
            position: 0.0,
            duration: 0.0,
            scrubbing: false,
            scrub_value: 0.0,
            resume_at: None,
            status_warn: false,
            error_streak: 0,
            last_resume_save: Instant::now(),
            opened: false,
            opening: None,
            hidden: false,
            keys_held: HashSet::new(),
            save_failed: false,
            video: None,
            video_gpu: render_state.and_then(video::gpu::VideoGpu::new),
            video_frames: VecDeque::new(),
            video_shown: false,
            rotation: 0,
            fullscreen: false,
            last_activity: Instant::now(),
            seek_preview_until: None,
            subtitles: None,
            subtitles_on: true,
            subtitle_delay: 0.0,
            subtitle_source: SubtitleSource::None,
            embedded: Vec::new(),
            embedded_idx: 0,
            subtitles_rx: None,
            chosen_rx: None,
            metrics,
            show_stats: false,
            session: session_log::SessionLog::new(system::log_folder()),
            last_video_pts: 0.0,
            chrome: egui::Vec2::ZERO,
            fitted: None,
            fit_pending: 0,
            fit_target: None,
            settings_open: false,
            palette: craft_palette::Palette::default(),
            quit: false,
            update_failure_logged: false,
            control,
            roots,
        };
        // // local-player-rs: provider TLS do update (100% Rust, caminho único).
        // Fica pendente no log e sai com a primeira linha da sessão.
        app.session.tls(&craft_update::tls::status_line());
        // "Abrir com": adiciona os arquivos de args na playlist e seleciona o
        // primeiro.
        app.add_files(args.into_iter().map(std::path::PathBuf::from).collect(), true);
        app
    }

    /// Seleciona a faixa `i` e manda o motor abrir.
    ///
    /// Sempre do começo: retomar de onde parou é uma ação EXPLÍCITA do usuário
    /// (botão "Retomar"), nunca automática. A posição salva fica em
    /// `resume_at` só para oferecer o botão.
    fn select(&mut self, i: usize) {
        let Some(path) = self.playlist.files.get(i).cloned() else {
            return;
        };
        self.remember_current();
        let saved = self.resume.of(&path);
        let start = open_position(false, saved, self.duration);
        self.resume_at = saved;
        self.idx = Some(i);
        self.now = file_name(&path);
        self.status.clear();
        self.status_warn = false;
        self.position = start;
        self.duration = 0.0;
        self.scrubbing = false;
        // A key held since the previous file is not for this one.
        self.keys_held.clear();
        self.last_resume_save = Instant::now();
        self.drop_video();
        self.last_video_pts = start;
        self.open(&path, start);
    }

    fn open(&mut self, path: &str, start: f64) {
        self.opened = false;
        self.opening = Some(Instant::now());
        self.engine.play(path, start, &self.audio_language);
    }

    /// Lembra a posição da faixa atual (memória; persistir é com `save_positions`).
    ///
    /// Só enquanto ela toca ou está pausada: depois do Stop, e antes de o motor
    /// abrir o arquivo, `position` não é um ponto dele e apagaria o que está salvo.
    fn remember_current(&mut self) {
        if !self.opened || self.transport == engine::Transport::Stopped {
            return;
        }
        let Some(i) = self.idx else { return };
        let Some(path) = self.playlist.files.get(i) else { return };
        if let Some(position) = place_to_remember(self.position, self.duration, self.resume.of(path)) {
            self.resume.remember(path, position);
        }
    }

    /// Writes the positions that changed, now. (The frames of the playback leave it to the thread: `save_soon`.)
    fn save_positions(&mut self) {
        let saved = self.resume.save();
        self.log_a_save(saved);
    }

    /// Writes the volume, the mute and the language of the audio, those that changed here.
    fn save_prefs(&mut self) {
        let now = resume::Prefs { volume: self.volume, muted: self.muted, audio_language: self.audio_language.clone() };
        let saved = self.player_store.save(&now);
        self.log_a_save(saved);
    }

    /// Writes the playlist and the height of its panel, those that changed here. A failure is told: the person changed
    /// the list, and it holds in this window alone.
    fn save_playlist(&mut self) {
        let saved = self.playlist_store.save(&self.playlist);
        self.tell_a_save(saved);
    }

    /// Writes the language, the theme and the update check, those that changed here, and tells a failure.
    fn save_config(&mut self) {
        let saved = self.store.save(&self.prefs);
        self.tell_a_save(saved);
    }

    /// A save that failed goes to the session's log, once until one works again: what it had to write is still
    /// pending, and goes with the next one.
    fn log_a_save(&mut self, saved: std::io::Result<()>) {
        match saved {
            Ok(()) => self.save_failed = false,
            Err(e) => {
                if !std::mem::replace(&mut self.save_failed, true) {
                    self.session.save_failed(&e.to_string());
                }
            }
        }
    }

    /// [`Self::log_a_save`], and the status line says it as well.
    fn tell_a_save(&mut self, saved: std::io::Result<()>) {
        if let Err(e) = &saved {
            self.status = tr_fmt("the settings could not be saved: {reason}", &[("reason", i18n::tr_text(&e.to_string()))]);
            self.status_warn = true;
        }
        self.log_a_save(saved);
    }

    /// Everything this window has to write and has not written yet: the last thing it does, and what it does when the
    /// Windows session ends. What did not change here is not written, so an older copy of it never goes over what
    /// another window saved since.
    fn save_everything(&mut self) {
        self.remember_current();
        self.save_positions();
        self.save_prefs();
        self.save_playlist();
        self.save_config();
    }

    /// Windows is signing out or shutting down, and may end the process as soon as `Ending` is handled, with no `Drop`.
    /// Everything is saved in `Query`, when there is still time, and again in `Ending`, what changed in between. The
    /// playback goes on: another app may cancel the end of the session.
    fn before_the_session_ends(&mut self, phase: eframe::SessionEndPhase) {
        if phase != eframe::SessionEndPhase::Cancelled {
            self.save_everything();
        }
    }

    /// Whether closing the app now would cut something the person or an agent started: a file dialog, a folder being
    /// read, a reply of the control channel. An update waits for it. Playing is not in it: the position is saved.
    fn work_in_progress(&self) -> bool {
        self.pickers.pending()
            || self.listings.iter().any(|listing| listing.since.elapsed() < LISTING_LIMIT)
            || self.control.as_ref().is_some_and(automation::control::Control::is_answering)
    }

    /// The update card for this frame (`show` is [`Updater::show_if`]), and what it asks for. The close goes through
    /// the window (`ViewportCommand::Close`): the updater's helper installs and starts the app again once it is gone.
    fn update_step(&mut self, ctx: &egui::Context, show: impl FnOnce(&mut Updater, &egui::Context, bool) -> Action) {
        let can_close = !self.work_in_progress();
        match show(&mut self.updater, ctx, can_close) {
            Action::None => {}
            // A página da release, para instalações que não se auto-atualizam (zip solto, dev build).
            Action::OpenUrl(url) => {
                if let Err(e) = system::open(&url) {
                    self.status = e;
                    self.status_warn = true;
                }
            }
            Action::Close => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        }
    }

    /// Reads the folder `dir` outside the UI thread: `read_dir` in a folder of the network has the slowness of the
    /// Explorer, and froze the window here.
    fn list_folder(&mut self, dir: String) {
        let (tx, files) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // The window may have closed since.
            let _ = tx.send(list_media(&dir).map(|files| Found { files, ..Found::default() }));
        });
        self.listings.push(Listing { files, since: Instant::now() });
    }

    /// The files that the person chose, in the dialog, by dropping them or by opening them with the app: with `open`, the
    /// first one starts. Those that only the disk tells what they are (it may be a slow one) are looked at in a thread.
    fn add_files(&mut self, paths: Vec<std::path::PathBuf>, open: bool) {
        if paths.iter().all(|p| is_media(p) && !is_ts(p)) {
            self.on_found(chosen(&paths, open));
            return;
        }
        let (tx, files) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // The window may have closed since.
            let _ = tx.send(Ok(chosen(&paths, open)));
        });
        self.listings.push(Listing { files, since: Instant::now() });
    }

    fn on_found(&mut self, found: Found) {
        let Found { files, left_out, open } = found;
        let (before, first) = (self.playlist.files.len(), files.first().cloned());
        queue::add_new(&mut self.playlist.files, files);
        if self.playlist.files.len() > before {
            self.save_playlist();
        }
        if open
            && self.idx.is_none()
            && let Some(i) = first.and_then(|first| self.playlist.files.iter().position(|f| *f == first))
        {
            self.select(i);
        }
        if let Some(why) = left_out {
            self.status = match why {
                LeftOut::NotText => tr("a file was left out: its name is not valid text").to_owned(),
                LeftOut::Unknown(name) => format!("{name}: {}", self.error_text(engine::ErrorKind::Unsupported)),
            };
            self.status_warn = true;
        }
    }

    /// What was found goes to the playlist.
    fn drain_listings(&mut self, ctx: &egui::Context) {
        for listing in std::mem::take(&mut self.listings) {
            match listing.files.try_recv() {
                Ok(Ok(found)) => self.on_found(found),
                Ok(Err(e)) => {
                    self.status = e;
                    self.status_warn = true;
                }
                Err(TryRecvError::Empty) => self.listings.push(listing),
                // Its thread panicked and will never answer.
                Err(TryRecvError::Disconnected) => {}
            }
        }
        if let Some(newest) = self.listings.iter().map(|listing| listing.since.elapsed()).min() {
            // The person who opened a film is waiting for it; a folder that takes long can take a little longer.
            ctx.request_repaint_after(Duration::from_millis(if newest < Duration::from_secs(1) { 15 } else { 150 }));
        }
    }

    /// Botão play/pause: tocando → pausa; pausado → retoma; parado → abre a
    /// faixa selecionada na posição atual.
    fn toggle_play(&mut self) {
        match self.transport {
            engine::Transport::Playing => self.engine.pause(),
            engine::Transport::Paused => self.engine.resume(),
            engine::Transport::Stopped => {
                if let Some(path) = self.idx.and_then(|i| self.playlist.files.get(i)).cloned() {
                    // Tentativa explícita do usuário: libera o freio do
                    // "pula a playlist" (falhas anteriores não bloqueiam).
                    self.error_streak = 0;
                    let start = self.position.max(0.0);
                    self.open(&path, start);
                }
            }
        }
    }

    fn stop_playback(&mut self) {
        self.remember_current();
        self.save_positions();
        self.engine.stop();
        self.opening = None;
        self.drop_video();
        self.transport = engine::Transport::Stopped;
        self.position = 0.0;
    }

    /// Posição que o botão "Retomar" oferece agora: a posição salva da faixa
    /// quando ela é digna de retomada (`resumable`) e ainda está à frente do
    /// ponto atual. Passado o ponto salvo, o botão desaparece.
    fn resume_point(&self) -> Option<f64> {
        let point = resumable(self.resume_at?, self.duration)?;
        (self.position + 5.0 < point).then_some(point)
    }

    /// Retomada explícita (botão "Retomar"): toca a faixa na posição salva.
    fn resume_playback(&mut self, point: f64) {
        let point = open_position(true, Some(point), self.duration);
        if point <= 0.0 {
            return;
        }
        match self.transport {
            engine::Transport::Stopped => {
                if let Some(path) = self.idx.and_then(|i| self.playlist.files.get(i)).cloned() {
                    self.error_streak = 0;
                    self.position = point;
                    self.last_video_pts = point;
                    self.open(&path, point);
                }
            }
            _ => self.seek_to(point),
        }
    }

    fn seek_to(&mut self, secs: f64) {
        let secs = if self.duration > 0.0 { secs.clamp(0.0, self.duration) } else { secs.max(0.0) };
        self.position = secs;
        self.engine.seek(secs);
        if let Some(v) = self.video.as_mut() {
            v.seek(secs);
        }
        self.video_frames.clear();
        // Relógio saltou: o "atraso" do frame antigo não é travada.
        self.last_video_pts = secs;
        // Em pausa não há repaint contínuo: repinta um instante para o frame
        // parado no novo ponto aparecer.
        self.seek_preview_until = Some(Instant::now() + Duration::from_millis(800));
    }

    /// There is a place to seek from: the engine opened the file, and it is playing or paused.
    fn can_step(&self) -> bool {
        self.idx.is_some() && self.opened && self.transport != engine::Transport::Stopped
    }

    /// `delta` seconds from here. `held` is the repeat of a key still down: it stops a step short of the end, and
    /// never ends the track. Of a file that doesn't say how long it is, the end is not known, and holding the key does
    /// nothing. A new press past the end does end it, and the file counts as watched.
    fn seek_relative(&mut self, delta: f64, held: bool) {
        if !self.can_step() {
            return;
        }
        let mut to = self.position + delta;
        if held && delta > 0.0 {
            let last = (self.duration - delta).max(0.0);
            if self.position >= last {
                return;
            }
            to = to.min(last);
        }
        self.seek_to(to);
    }

    fn play_prev(&mut self) {
        let Some(i) = self.idx else { return };
        self.error_streak = 0;
        match queue::prev_index(self.playlist.files.len(), i) {
            Some(p) => self.select(p),
            // No começo da lista: "anterior" reinicia a faixa.
            None => self.seek_to(0.0),
        }
    }

    fn play_next(&mut self) {
        let Some(i) = self.idx else { return };
        self.error_streak = 0;
        if let Some(n) = queue::next_index(self.playlist.files.len(), i) {
            self.select(n);
        }
    }

    /// The track is over, and the playlist goes on by itself. One that played to its `ended` starts again the next time;
    /// one that failed (it didn't open, the disk is gone, a frame was refused) keeps the position it had.
    fn on_track_over(&mut self, ended: bool) {
        self.opening = None;
        let Some(i) = self.idx else { return };
        if ended && let Some(path) = self.playlist.files.get(i) {
            self.resume.remember(path, 0.0);
        }
        self.save_positions();
        let len = self.playlist.files.len();
        // A playlist inteira falhando não pode virar loop infinito.
        if self.error_streak >= len.max(1) {
            self.error_streak = 0;
            self.transport = engine::Transport::Stopped;
            self.position = 0.0;
            return;
        }
        match queue::next_index(len, i) {
            Some(n) => {
                // The next one would take the reason away before it was read.
                let why = (!ended && self.status_warn).then(|| format!("{}: {}", self.now, self.status));
                self.select(n);
                if let Some(why) = why {
                    self.status = why;
                    self.status_warn = true;
                }
            }
            None => {
                self.transport = engine::Transport::Stopped;
                self.position = 0.0;
            }
        }
    }

    fn handle_engine_event(&mut self, ev: engine::Event) {
        match ev {
            engine::Event::DurationKnown(d) => {
                self.duration = d;
                self.opened = true;
                self.opening = None;
                self.error_streak = 0;
                // Sessão de reprodução: linha com data/arquivo/codec/res/fps no
                // log automático (os metadados chegam pelo `Metrics` do motor).
                if let Some(path) = self.idx.and_then(|i| self.playlist.files.get(i)).cloned()
                    && let Some(info) = self.metrics.snapshot().track
                {
                    self.session.track(&path, &info);
                }
            }
            engine::Event::PositionHint { position, duration } => {
                self.position = position;
                if duration > 0.0 {
                    self.duration = duration;
                }
            }
            engine::Event::State(t) => {
                if t == engine::Transport::Stopped {
                    // If the file failed halfway, this is how far it got.
                    self.remember_current();
                }
                self.transport = t;
                if t == engine::Transport::Stopped {
                    self.position = 0.0;
                    self.drop_video();
                }
            }
            engine::Event::TrackEnded => self.on_track_over(true),
            engine::Event::TrackFailed => self.on_track_over(false),
            engine::Event::SeekFailed { position } => {
                // Busca recusada: a faixa segue tocando no ponto restaurado.
                // Nada de `on_track_over` aqui (o bug do MP3 que pulava).
                self.position = position;
                if let Some(v) = self.video.as_mut() {
                    v.seek(position);
                }
                self.video_frames.clear();
                self.last_video_pts = position;
                self.status = self.error_text(engine::ErrorKind::Seek).to_owned();
                self.status_warn = true;
            }
            engine::Event::Error(e) => {
                // Thread do motor morta = anomalia no log automático.
                if e.kind() == engine::ErrorKind::Engine {
                    self.session.engine_dead(&e.to_string());
                    self.opening = None;
                }
                // Busca recusada não passa por aqui: vem como `SeekFailed` e
                // não conta para o "pula a playlist" (a faixa continua).
                self.error_streak += 1;
                self.status = self.error_text(e.kind()).to_owned();
                self.status_warn = true;
                say!("engine: {e}");
            }
            engine::Event::AudioTracks { path, tracks, active } => self.on_audio_tracks(&path, tracks, active),
            engine::Event::VideoOpened(mut pipeline) => {
                if self.hidden {
                    pipeline.watch(false, 0.0);
                } else if self.engine.sought() {
                    // It starts where `play` said, and the sound was sent elsewhere while the file opened.
                    pipeline.seek(self.engine.position_now());
                }
                self.video = Some(pipeline);
                self.video_frames.clear();
                self.video_shown = false;
                // Legenda externa: procurada ao lado do vídeo agora que sabemos
                // que a faixa tem imagem (arquivo só de áudio não tem overlay).
                self.load_subtitles();
                // Janela no tamanho do vídeo (1:1) na abertura da faixa.
                self.schedule_window_fit();
                if self.video_gpu.is_none() {
                    self.status = tr("The graphics of this computer cannot draw the video: only the sound plays").to_owned();
                    self.status_warn = true;
                }
            }
        }
    }

    /// Solta o pipeline de vídeo (a thread de decode recebe Stop no Drop).
    fn drop_video(&mut self) {
        self.video = None;
        self.video_frames.clear();
        self.video_shown = false;
        self.seek_preview_until = None;
        self.last_video_pts = 0.0;
        // Sem imagem não há onde desenhar a legenda (e o atraso é por faixa).
        self.subtitles = None;
        self.subtitle_delay = 0.0;
        self.subtitle_source = SubtitleSource::None;
        // Extração em andamento é descartada: o canal antigo cai e o resultado
        // tardio não contamina a próxima faixa.
        self.embedded.clear();
        self.embedded_idx = 0;
        self.subtitles_rx = None;
        self.chosen_rx = None;
        // The audio tracks belong to the container that just closed.
        self.audio_tracks.clear();
        self.audio_idx = 0;
        self.audio_requested = None;
    }

    /// The engine opened a container with several audio tracks, or switched to another: keep the list
    /// (A key, the track button) and say which one plays.
    /// Only the engine's answer moves the button: a switch that fails leaves the track that still plays,
    /// and the language is remembered only once the track the user asked for is playing.
    fn on_audio_tracks(&mut self, path: &str, tracks: Vec<engine::AudioTrackInfo>, active: usize) {
        // A late answer about the file that was playing before (A, then next track at once) is dropped.
        if self.idx.and_then(|i| self.playlist.files.get(i)).is_none_or(|current| current != path) {
            return;
        }
        let switched = !self.audio_tracks.is_empty();
        if self.audio_requested.take() == Some(active)
            && let Some(language) = tracks.get(active).map(|t| t.language.trim().to_owned())
            && !language.is_empty()
            && !language.eq_ignore_ascii_case("und")
        {
            self.audio_language = language;
            self.save_prefs();
        }
        self.audio_idx = active.min(tracks.len().saturating_sub(1));
        self.audio_tracks = tracks;
        let Some(track) = self.audio_tracks.get(self.audio_idx) else { return };
        let label = if switched { tr("Audio track (A)") } else { tr("Audio tracks (A)") };
        let says = format!("{label} {}/{}: {}", self.audio_idx + 1, self.audio_tracks.len(), track.describe());
        if switched {
            // The answer to the A key.
            self.status = says;
            self.status_warn = false;
        } else {
            self.mention(says);
        }
    }

    /// Says something nobody asked for, unless there is a warning on the screen: that one has to be read.
    fn mention(&mut self, says: String) {
        if !self.status_warn {
            self.status = says;
        }
    }

    /// The audio-track button of the control bar (only with two or more tracks): it shows the playing
    /// track's language (or its number) and switches to the next one, like the A key.
    fn audio_track_button(&mut self, ui: &mut egui::Ui) {
        let count = self.audio_tracks.len();
        let Some(track) = self.audio_tracks.get(self.audio_idx) else { return };
        let language = track.language.trim();
        let text = if language.is_empty() || language.eq_ignore_ascii_case("und") {
            format!("{}/{count}", self.audio_idx + 1)
        } else {
            language.to_uppercase()
        };
        let detail = format!("{}/{count} · {}", self.audio_idx + 1, track.describe());
        let name = format!("{}: {detail}", tr("Audio track (A)"));
        let response = ui
            .add(egui::Button::new(egui::RichText::new(text).small()).min_size(icons::BUTTON))
            .on_hover_text(format!("{}\n{detail}", tr("Audio track (A)")));
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name.clone()));
        if response.clicked() {
            self.cycle_audio_track();
        }
    }

    /// A key and the track button: the next audio track of the container. The language picked is
    /// remembered for the next file.
    fn cycle_audio_track(&mut self) {
        if self.audio_tracks.len() < 2 {
            return;
        }
        // Pressed again before the engine answered: go on from the track asked for, not the old one.
        let next = (self.audio_requested.unwrap_or(self.audio_idx) + 1) % self.audio_tracks.len();
        self.audio_requested = Some(next);
        self.engine.select_audio_stream(next);
    }

    /// Mute/unmute (botão e tecla M), persistindo a preferência.
    fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        self.engine.set_muted(self.muted);
        self.save_prefs();
    }

    /// Fullscreen pela viewport do eframe/egui.
    fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        self.set_fullscreen(ctx, !self.fullscreen);
    }

    fn set_fullscreen(&mut self, ctx: &egui::Context, on: bool) {
        if self.fullscreen == on {
            return;
        }
        self.fullscreen = on;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
        // Entrar em fullscreen é "assistir": os controles somem logo.
        if on {
            self.last_activity = Instant::now() - Duration::from_secs(10);
        } else {
            self.last_activity = Instant::now();
        }
        ctx.request_repaint();
    }

    /// Gira o vídeo em quartos (`delta` = +1/−1).
    fn rotate(&mut self, ctx: &egui::Context, delta: i32) {
        self.rotation = (i32::from(self.rotation) + delta).rem_euclid(4) as u8;
        if let Some(gpu) = self.video_gpu.as_ref() {
            gpu.set_rotation(self.rotation);
        }
        ctx.request_repaint();
    }

    /// Janela no tamanho do vídeo (pedido do João): pixels do vídeo = pixels da
    /// tela, mais o chrome INTERNO do app (topo + controles + playlist) para o
    /// quadro não ser encolhido pelo layout. O `fit_to_work_area_with_chrome`
    /// faz o cap na área útil: vídeo maior que o monitor abre no maior tamanho
    /// que cabe, nunca numa janela maior que a tela.
    ///
    /// Roda em toda abertura de faixa de vídeo, mas só AGE quando a resolução
    /// de exibição MUDA. Escolha (documentada no ROADMAP): episódios de mesmo
    /// tamanho não re-ajustam a janela, então um resize manual do usuário
    /// sobrevive à troca de faixa; faixas de tamanhos diferentes voltam ao
    /// tamanho do vídeo, como o player antigo abria. Fullscreen manda.
    fn schedule_window_fit(&mut self) {
        if self.fullscreen {
            return;
        }
        let Some(pipeline) = self.video.as_ref() else { return };
        let (w, h) = window_video_px(pipeline.info.width, pipeline.info.height, pipeline.info.par, self.rotation);
        // Mesma resolução de exibição: a janela já é (ou o usuário escolheu) o
        // tamanho dela — não mexe.
        if w == 0 || h == 0 || self.fitted == Some((w, h)) {
            return;
        }
        self.fitted = Some((w, h));
        self.fit_target = None;
        // Duas/três passadas: a primeira mede o chrome da janela ANTIGA (na
        // abertura do app ela é a 480×600 inicial, onde as barras quebram linha
        // e ficam mais altas); depois do resize o chrome é medido de novo e o
        // alvo é recalculado até estabilizar.
        self.fit_pending = 3;
    }

    /// Aplica o ajuste agendado depois que o chrome do frame foi medido.
    fn pump_window_fit(&mut self, ctx: &egui::Context) {
        if self.fit_pending == 0 {
            return;
        }
        self.fit_pending -= 1;
        // Sem medida do chrome (primeiro frame, painéis escondidos por
        // inatividade) não dá para acertar 1:1 — a próxima passada acerta.
        if self.fullscreen || self.chrome.y <= 0.0 {
            return;
        }
        let Some(pipeline) = self.video.as_ref() else { return };
        let (w, h) = window_video_px(pipeline.info.width, pipeline.info.height, pipeline.info.par, self.rotation);
        if w == 0 || h == 0 {
            return;
        }
        // O chrome interno é do layout (points) e NÃO escala com o vídeo; o
        // helper desconta ele da área útil antes de encolher (pixels).
        let chrome_px = self.chrome.y * ctx.pixels_per_point();
        let (inner, pos) = workarea::fit_to_work_area_with_chrome(ctx, w as f32, h as f32, chrome_px);
        if self.fit_target.is_some_and(|t| (t - inner).length() < 1.5) {
            return;
        }
        self.fit_target = Some(inner);
        // Diagnóstico: uma linha por comando de resize (o `--probe`/`--bench`
        // não passam por aqui; sem console no release, é inofensivo).
        let (atual_inner, atual_outer) = ctx.input(|i| (i.viewport().inner_rect, i.viewport().outer_rect));
        say!(
            "janela 1:1: alvo {:.0}x{:.0} pts (video {w}x{h}px, chrome {chrome_px:.0}px, ppp {:.2}) \
             atual inner={atual_inner:?} outer={atual_outer:?}",
            inner.x,
            inner.y,
            ctx.pixels_per_point()
        );
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(inner));
        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
    }

    /// Atalhos de teclado (só fora de campo de texto). O overlay volta
    /// sozinho porque qualquer tecla conta como atividade.
    ///
    /// Under a dialog (the update card, the Settings, any other modal) or with the palette open the player reads no
    /// key: Esc, the space and the arrows are theirs. `craft-update` already keeps the keys of its card, and this
    /// doesn't count on it.
    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let modal = self.settings_open || ctx.memory(|m| m.top_modal_layer()).is_some();
        // Ctrl+K: a paleta (o Player não dá outro uso ao atalho).
        if !modal && craft_palette::Palette::shortcut_pressed(ctx) {
            self.palette.toggle();
        }
        if modal || self.palette.is_open() || ctx.egui_wants_keyboard_input() {
            // A key that is down now went to whoever has the keyboard: when that closes, its repeats are not ours.
            self.keys_held.clear();
            return;
        }
        let shift = ctx.input(|i| i.modifiers.shift);
        for (key, held) in self.keys_pressed(ctx) {
            match key {
                egui::Key::F => self.toggle_fullscreen(ctx),
                egui::Key::Escape if self.fullscreen => self.set_fullscreen(ctx, false),
                egui::Key::D => {
                    // Overlay de diagnóstico (tecla D), só com vídeo.
                    self.show_stats = !self.show_stats;
                    ctx.request_repaint();
                }
                egui::Key::R => self.rotate(ctx, if shift { -1 } else { 1 }),
                egui::Key::Space if self.idx.is_some() => self.toggle_play(),
                egui::Key::M => self.toggle_mute(),
                egui::Key::S => self.toggle_subtitles(),
                egui::Key::C => self.cycle_subtitle_track(),
                egui::Key::A => self.cycle_audio_track(),
                egui::Key::Z => self.adjust_subtitle_delay(-0.5),
                egui::Key::X => self.adjust_subtitle_delay(0.5),
                egui::Key::ArrowLeft => self.seek_relative(-5.0, held),
                egui::Key::ArrowRight => self.seek_relative(5.0, held),
                _ => {}
            }
        }
    }

    /// The keys that act in this pass, each once, and whether it is by being held. The repeats of a key held down count
    /// only for [`KEYS_THAT_REPEAT`], and only if the player had the keyboard when it went down.
    fn keys_pressed(&mut self, ctx: &egui::Context) -> Vec<(egui::Key, bool)> {
        let mut acting: Vec<(egui::Key, bool)> = Vec::new();
        ctx.input(|i| {
            for event in &i.events {
                let egui::Event::Key { key, pressed, repeat, .. } = event else { continue };
                if !pressed {
                    self.keys_held.remove(key);
                    continue;
                }
                if !repeat {
                    self.keys_held.insert(*key);
                }
                let ours = !repeat || KEYS_THAT_REPEAT.contains(key) && self.keys_held.contains(key);
                if !ours {
                    continue;
                }
                match acting.iter_mut().find(|(other, _)| other == key) {
                    // Pressed anew in the same pass: the press counts, not the repeat.
                    Some((_, held)) => *held &= *repeat,
                    None => acting.push((*key, *repeat)),
                }
            }
        });
        acting
    }

    /// Liga/desliga a legenda (tecla S e botão CC). Sem legenda carregada não
    /// faz nada (o botão fica desabilitado).
    fn toggle_subtitles(&mut self) {
        if self.subtitles.is_some() {
            self.subtitles_on = !self.subtitles_on;
        }
    }

    /// Ajusta o atraso da legenda (+ = aparece depois) e anuncia no overlay de
    /// status, que já existe na barra de controles.
    fn adjust_subtitle_delay(&mut self, delta: f64) {
        if self.subtitles.is_none() {
            return;
        }
        self.subtitle_delay = (self.subtitle_delay + delta).clamp(-60.0, 60.0);
        self.status = format!("{} {:+.1} {}", tr("Subtitle delay"), self.subtitle_delay, tr("s"));
        self.status_warn = false;
    }

    /// Carrega a legenda da faixa atual: arquivo externo ao lado do vídeo
    /// primeiro (é mais explícito) e, se não houver, as faixas embutidas do
    /// container, tudo em thread própria (`poll_subtitles` recebe). Sem nada legível, o player segue
    /// sem legenda.
    fn load_subtitles(&mut self) {
        self.subtitles = None;
        self.subtitle_delay = 0.0;
        self.subtitle_source = SubtitleSource::None;
        self.embedded.clear();
        self.embedded_idx = 0;
        self.chosen_rx = None;
        self.subtitles_rx = None;
        let Some(path) = self.idx.and_then(|i| self.playlist.files.get(i)).cloned() else {
            return;
        };
        let preferred = subtitle::preferred_language(i18n::active_code());
        let wanted = self.engine.wanted();
        let (tell, found) = std::sync::mpsc::channel();
        std::thread::spawn(move || subtitle::look_for(std::path::Path::new(&path), preferred, wanted, &tell));
        self.subtitles_rx = Some(found);
    }

    /// A subtitle file the user chose (dropped on the window or picked): it replaces the one showing,
    /// for this video, and the subtitles are turned on. The embedded tracks stay in the list (C key).
    fn load_subtitle_file(&mut self, file: &std::path::Path) {
        if self.video.is_none() {
            return;
        }
        let file = file.to_path_buf();
        let (tell, read) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            // The video may have closed since.
            let _ = tell.send((name, subtitle::Subtitles::load(&file)));
        });
        self.chosen_rx = Some(read);
    }

    fn on_chosen_subtitles(&mut self, name: &str, read: Result<subtitle::Subtitles, String>) {
        match read {
            Ok(subs) => {
                say!("engine: legenda: externa escolhida {}", subs.path);
                self.subtitles = Some(Arc::new(subs));
                self.subtitles_on = true;
                self.subtitle_delay = 0.0;
                self.subtitle_source = SubtitleSource::External;
                self.status = format!("{}: {name}", tr("Subtitles (S)"));
                self.status_warn = false;
            }
            Err(e) => {
                say!("engine: legenda: {e}");
                self.subtitle_refused(name);
            }
        }
    }

    fn subtitle_refused(&mut self, name: &str) {
        self.status = format!("{}: {name}", tr("Could not read the subtitle file"));
        self.status_warn = true;
    }

    /// "Load subtitle file…": the native picker, in the video's folder (answer in a later frame).
    fn ask_subtitle_file(&self, ctx: &egui::Context) {
        let folder =
            self.idx.and_then(|i| self.playlist.files.get(i)).and_then(|p| std::path::Path::new(p).parent().map(std::path::Path::to_path_buf));
        self.pickers.ask_subtitle(ctx, tr("Subtitles"), subtitle::EXTENSIONS, folder);
    }

    /// What the threads that read subtitles have found.
    fn poll_subtitles(&mut self, ctx: &egui::Context) {
        while let Some(rx) = &self.subtitles_rx {
            match rx.try_recv() {
                // One the person chose meanwhile stays.
                Ok(subtitle::Found::External(subs)) if self.subtitle_source != SubtitleSource::External => {
                    self.subtitles = Some(Arc::new(subs));
                    self.subtitle_source = SubtitleSource::External;
                }
                Ok(subtitle::Found::External(_)) => {}
                Ok(subtitle::Found::Refused(name)) => self.subtitle_refused(&name),
                Ok(subtitle::Found::Embedded(tracks)) => self.on_embedded_ready(tracks),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => self.subtitles_rx = None,
            }
        }
        if let Some(rx) = &self.chosen_rx {
            match rx.try_recv() {
                Ok((name, read)) => {
                    self.chosen_rx = None;
                    self.on_chosen_subtitles(&name, read);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.chosen_rx = None,
            }
        }
        if self.subtitles_rx.is_some() || self.chosen_rx.is_some() {
            ctx.request_repaint_after(Duration::from_millis(120));
        }
    }

    /// Faixas embutidas chegaram: guarda a lista (tecla C) e exibe a escolhida
    /// pelo idioma do app/sistema (primeira quando nenhuma casa).
    fn on_embedded_ready(&mut self, tracks: Vec<subtitle::Embedded>) {
        if tracks.is_empty() {
            return;
        }
        let preferred = subtitle::preferred_language(i18n::active_code());
        // Externa carregada vence a faixa do container (regra única testada em
        // `subtitle::choose_source`; aqui normalmente a extração nem foi iniciada).
        let has_external = matches!(self.subtitle_source, SubtitleSource::External);
        let Some(subtitle::Source::Embedded(ix)) = subtitle::choose_source(has_external, &tracks, preferred) else {
            // Still there for the C key.
            self.embedded = tracks;
            return;
        };
        let (language, codec, count) = (tracks[ix].language.clone(), tracks[ix].codec.clone(), tracks.len());
        say!("engine: legenda: embutida {language} ({codec}), {count} faixa(s) — exibindo a {}/{}", ix + 1, count);
        self.subtitles = Some(tracks[ix].subs.clone());
        self.embedded = tracks;
        self.embedded_idx = ix;
        self.subtitle_source = SubtitleSource::Embedded { language: language.clone(), codec: codec.clone() };
        self.mention(format!("{}: {} · {} · {}", tr("Subtitles (S)"), tr("embedded"), language, codec));
    }

    /// The embedded track that the C key goes to: the one after the track showing or, when what shows is a file, the first.
    fn next_embedded(&self) -> Option<usize> {
        let count = self.embedded.len();
        if matches!(self.subtitle_source, SubtitleSource::Embedded { .. }) {
            (count > 1).then(|| (self.embedded_idx + 1) % count)
        } else {
            (count > 0).then_some(0)
        }
    }

    /// Tecla C: próxima faixa embutida. Liga a legenda de volta se o usuário
    /// tinha desligado com S.
    fn cycle_subtitle_track(&mut self) {
        let Some(next) = self.next_embedded() else { return };
        self.embedded_idx = next;
        let (ix, count, language, codec) = (
            self.embedded_idx,
            self.embedded.len(),
            self.embedded[self.embedded_idx].language.clone(),
            self.embedded[self.embedded_idx].codec.clone(),
        );
        say!("engine: legenda: faixa embutida {}/{count}: {language} ({codec})", ix + 1);
        self.subtitles = Some(self.embedded[ix].subs.clone());
        self.subtitles_on = true;
        self.subtitle_source = SubtitleSource::Embedded { language: language.clone(), codec: codec.clone() };
        self.status = format!("{} {}/{}: {language} · {codec}", tr("Subtitle track (C)"), ix + 1, count);
        self.status_warn = false;
    }

    /// Qualquer mouse/tecla recente mantém os controles visíveis.
    fn note_activity(&mut self, ctx: &egui::Context) {
        let active = ctx.input(|i| i.pointer.delta() != egui::Vec2::ZERO || !i.events.is_empty());
        if active {
            self.last_activity = Instant::now();
        }
    }

    /// Drena o pipeline de vídeo, escolhe o frame devido pelo relógio mestre e
    /// sobe para a GPU. Fim/erro de vídeo seguem o mesmo fluxo do áudio.
    fn pump_video(&mut self, ctx: &egui::Context) {
        let Some(pipeline) = self.video.as_mut() else { return };
        let generation = pipeline.generation;
        let par = pipeline.info.par;
        let hdr_peak = pipeline.info.hdr_peak_nits;
        // hwdec da faixa: o log de sessão ganha uma linha quando o modo fica
        // conhecido (hardware, software, ou a queda para o software no meio).
        self.session.hwdec(&self.metrics.hw_usage());
        let mut messages = Vec::new();
        while let Some(msg) = pipeline.try_recv() {
            messages.push(msg);
        }
        let mut failure: Option<(engine::ErrorKind, String)> = None;
        for msg in messages {
            match msg {
                engine::VideoMsg::Frame { frame, generation: g } => {
                    if g == generation && !self.hidden {
                        self.video_frames.push_back(frame);
                    }
                }
                engine::VideoMsg::End { generation: g } => pipeline.over |= g == generation,
                engine::VideoMsg::Error { generation: g, kind, detail } => {
                    if g == generation && failure.is_none() {
                        failure = Some((kind, detail));
                    }
                }
            }
        }

        let ended = pipeline.over && !pipeline.has_audio();
        let clock = self.engine.position_now();
        // Política de skip: sempre o frame mais novo já vencido; o backlog vira
        // descarte (`dropped`), nunca reprodução acelerada para "correr atrás".
        // Como todo frame vencido sai da fila aqui, a profundidade que sobra é
        // só de frames futuros — limitada pelo pacing do decode (lead de 250 ms).
        let decision = video::present::take_due(&mut self.video_frames, clock, video::present::LATE_WINDOW);
        if decision.dropped > 0 {
            self.metrics.note_dropped(decision.dropped as u64, decision.dropped_late as u64);
            self.session.dropped(decision.dropped, self.video_frames.len());
        }
        self.metrics.set_ring_depth(self.video_frames.len());

        let mut uploaded = false;
        if let Some(frame) = decision.frame {
            self.metrics.note_late(decision.late);
            self.session.late(decision.late);
            let frame_pts = frame.pts;
            if let Some(gpu) = &self.video_gpu {
                let started = Instant::now();
                match gpu.upload(&frame, par, self.rotation, hdr_peak) {
                    Ok(()) => {
                        let elapsed = started.elapsed();
                        self.metrics.note_upload(elapsed);
                        self.session.upload(elapsed);
                        self.metrics.note_presented();
                        self.video_shown = true;
                        self.last_video_pts = frame_pts;
                        uploaded = true;
                    }
                    Err(video::gpu::UploadError::TooLarge(detail)) => failure = Some((engine::ErrorKind::TooLarge, detail)),
                    Err(video::gpu::UploadError::Invalid(detail)) => failure = Some((engine::ErrorKind::Decode, detail)),
                }
            }
        } else if self.transport.is_playing() && !self.hidden {
            // Fila vazia mas o relógio andou: o vídeo está parado (decode
            // travado/abertura lenta) mesmo sem frame atrasado para medir.
            let behind = clock - self.last_video_pts;
            if behind > video::present::LATE_WINDOW {
                self.session.late(behind);
            }
        }

        if let Some((kind, detail)) = failure {
            say!("engine: vídeo: {detail}");
            self.status = self.error_text(kind).to_owned();
            self.status_warn = true;
            self.error_streak += 1;
            self.stop_playback();
            self.on_track_over(false);
            return;
        }
        if ended {
            // Vídeo mudo acabou: com áudio, quem decide o fim é o ring.
            self.stop_playback();
            self.on_track_over(true);
            return;
        }
        if uploaded {
            ctx.request_repaint();
        }
    }

    /// Área central quando há vídeo: preto + paint callback do frame atual.
    fn show_video(&mut self, ui: &mut egui::Ui) {
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, egui::CornerRadius::ZERO, egui::Color32::BLACK);
        let response = ui.allocate_rect(rect, egui::Sense::click());
        if response.double_clicked() {
            self.toggle_fullscreen(ui.ctx());
        }
        if self.video_shown {
            if let Some(gpu) = self.video_gpu.as_ref() {
                let shape = gpu.shape(rect);
                ui.painter().add(shape);
            }
            self.show_subtitle(ui, rect);
        }
        if self.show_stats {
            self.stats_overlay(ui, rect);
        }
        // Senão: preto até o primeiro frame (o decode leva poucos ms).
    }

    /// Overlay técnico da tecla D (inglês monoespaçado de propósito: é
    /// diagnóstico, não UI de produto — logo não passa pelo i18n).
    fn stats_overlay(&self, ui: &egui::Ui, rect: egui::Rect) {
        let s = self.metrics.snapshot();
        let hdr = self.video_gpu.as_ref().and_then(|g| g.tone_map()).map(|t| t.label());
        let pipeline = self.video_gpu.as_ref().and_then(|g| g.pipeline_label());
        let text = stats_text(&s, self.position, self.duration, hdr.as_deref(), pipeline.as_deref());
        let galley = ui.painter().layout_no_wrap(text, egui::FontId::monospace(12.0), egui::Color32::from_gray(235));
        let pad = egui::vec2(10.0, 8.0);
        let bg = egui::Rect::from_min_size(rect.min + egui::vec2(12.0, 12.0), galley.size() + pad * 2.0);
        let painter = ui.painter();
        painter.rect_filled(bg, egui::CornerRadius::same(6), egui::Color32::from_black_alpha(190));
        painter.galley(bg.min + pad, galley, egui::Color32::from_gray(235));
    }

    /// Legenda por cima do vídeo: dentro do letterbox, com o estilo que o
    /// arquivo declara (SRT/VTT usam o padrão — caixa semitransparente; ASS usa
    /// contorno, cor, tamanho e alinhamento do script).
    fn show_subtitle(&self, ui: &egui::Ui, rect: egui::Rect) {
        let (Some(subs), Some(pipeline)) = (self.subtitles.as_ref(), self.video.as_ref()) else { return };
        if !self.subtitles_on {
            return;
        }
        // O atraso desloca o relógio de consulta: + = a fala entra depois.
        let time = self.engine.position_now() - self.subtitle_delay;
        let Some(cue) = subs.cue_at(time) else { return };
        let aspect = video::geometry::display_aspect(pipeline.info.width, pipeline.info.height, pipeline.info.par, self.rotation);
        let viewport = video::geometry::Rect::new(rect.min.x, rect.min.y, rect.width(), rect.height());
        let inner = video::geometry::letterbox(viewport, aspect, 1.0);
        if inner.w < 2.0 || inner.h < 2.0 {
            return;
        }
        // Tamanho em fração da altura da imagem (no SRT/VTT o padrão é 5%,
        // no ASS vem do `PlayRes` do script).
        let font_px = (inner.h * cue.style.size).clamp(9.0, (inner.h * 0.45).max(9.0));
        let margins = subtitle::Margins {
            left: cue.style.margin_l * inner.w,
            right: cue.style.margin_r * inner.w,
            top: cue.style.margin_v * inner.h,
            bottom: cue.style.margin_v * inner.h,
        };
        let font_id = egui::FontId::new(
            font_px,
            match cue.style.family {
                subtitle::Family::Monospace => egui::FontFamily::Monospace,
                subtitle::Family::Proportional => egui::FontFamily::Proportional,
            },
        );
        let wrap = (inner.w - margins.left - margins.right).max(1.0);
        let base = rgb(cue.style.color);
        // Uma passada por cor: o contorno do ASS precisa da MESMA galley pintada
        // no `OutlineColour`, e a cor por seção venceria o fallback do painter.
        let build = |override_color: Option<egui::Color32>| {
            let mut job = egui::text::LayoutJob::default();
            job.wrap.max_width = wrap;
            for segment in &cue.segments {
                let color = override_color.unwrap_or_else(|| segment.color.map_or(base, rgb));
                job.append(
                    &segment.text,
                    0.0,
                    egui::TextFormat { font_id: font_id.clone(), color, italics: segment.italic || cue.style.italic, ..Default::default() },
                );
            }
            job
        };
        let painter = ui.painter();
        let galley = painter.layout_job(build(None));
        let pad = if cue.style.backdrop == subtitle::Backdrop::Box { (font_px * 0.22).max(2.0) } else { 0.0 };
        let placed = subtitle::place(inner, (galley.size().x + pad * 2.0, galley.size().y + pad * 2.0), &cue.anchor, margins);
        let origin = egui::pos2(placed.x + pad, placed.y + pad);
        match cue.style.backdrop {
            subtitle::Backdrop::Box => {
                let bg = egui::Rect::from_min_size(egui::pos2(placed.x, placed.y), egui::vec2(placed.w, placed.h));
                painter.rect_filled(bg, egui::CornerRadius::same(4), egui::Color32::from_black_alpha(130));
            }
            subtitle::Backdrop::Outline => {
                let outline = painter.layout_job(build(Some(rgb(cue.style.outline))));
                let thickness = (font_px * 0.055).max(1.0);
                for (dx, dy) in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0)] {
                    painter.galley(origin + egui::vec2(dx * thickness, dy * thickness), outline.clone(), rgb(cue.style.outline));
                }
            }
        }
        painter.galley(origin, galley.clone(), base);
        // "Negrito" do ASS: a egui não tem fonte pesada registrada, então a
        // segunda passada de meio pixel engrossa o traço.
        if cue.style.bold || cue.segments.iter().any(|s| s.bold) {
            painter.galley(origin + egui::vec2(0.6, 0.0), galley, base);
        }
    }

    /// Altura alocada da barra de seek (o trilho é fino; 16 evita o vão morto do
    /// padrão de 20 px em cima e embaixo).
    const SEEK_BAR_H: f32 = 16.0;

    /// Barra de controles do player (painel na janela, overlay no fullscreen).
    ///
    /// Linha 1: transporte + relógio (esquerda) e volume/tela cheia/legenda
    /// (direita). Linha 2: seek de largura cheia. Depois: "Retomar" (só com
    /// posição salva digna) e a linha de status. Os ícones são desenhados
    /// (`src/icons.rs`): os glyphs de fonte que estavam aqui (⏮ ▶ ⏸ ⏹ ⏭ 🔇 🔊)
    /// não existem nas fontes embutidas e saíam todos com o MESMO glifo de
    /// "falta" — o bug dos quatro botões idênticos do print.
    fn controls_panel(&mut self, ui: &mut egui::Ui) {
        let can_play = self.idx.is_some();
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.horizontal(|ui| {
            if icons::icon_button(ui, icons::Icon::Previous, tr("Previous"), false, can_play).on_hover_text(tr("Previous")).clicked() {
                self.play_prev();
            }
            let (icon, hover) = if self.transport.is_playing() { (icons::Icon::Pause, tr("Pause")) } else { (icons::Icon::Play, tr("Play")) };
            if icons::icon_button(ui, icon, hover, false, can_play).on_hover_text(hover).clicked() {
                self.toggle_play();
            }
            if icons::icon_button(ui, icons::Icon::Stop, tr("Stop"), false, can_play).on_hover_text(tr("Stop")).clicked() {
                self.stop_playback();
            }
            if icons::icon_button(ui, icons::Icon::Next, tr("Next"), false, can_play).on_hover_text(tr("Next")).clicked() {
                self.play_next();
            }
            ui.add_space(10.0);
            // Relógio em fonte de largura fixa: o tempo não "pula" a cada segundo.
            ui.label(egui::RichText::new(clock_text(self.position, self.duration)).monospace());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (icon, hover) = if self.muted { (icons::Icon::Muted, tr("Unmute (M)")) } else { (icons::Icon::Volume, tr("Mute (M)")) };
                if icons::icon_button(ui, icon, hover, self.muted, true).on_hover_text(hover).clicked() {
                    self.toggle_mute();
                }
                // O volume come o que sobra da linha: com vídeo aparecem girar
                // e legenda, e o slider encolhe em vez de estourar por cima do
                // relógio (janela de 480 pts).
                // The audio-track button (dual audio) takes one more slot; the CC group has 8 pts of air.
                let trailing = if self.video.is_some() { 3.0 } else { 1.0 } + if self.audio_tracks.len() >= 2 { 1.0 } else { 0.0 };
                let air = if self.video.is_some() { 8.0 } else { 0.0 };
                let reserved = trailing * (icons::BUTTON.x + ui.spacing().item_spacing.x) + air + 4.0;
                ui.spacing_mut().slider_width = (ui.available_width() - reserved).clamp(40.0, 96.0);
                let volume = ui
                    .scope(|ui| {
                        accent_fill(ui);
                        ui.add(egui::Slider::new(&mut self.volume, 0.0..=100.0).show_value(false).trailing_fill(true))
                    })
                    .inner
                    .on_hover_text(tr("Volume"));
                // O nome do controle para leitores de tela (a dica só aparece com o mouse).
                let volume_now = self.volume;
                volume.widget_info(|| egui::WidgetInfo::slider(true, volume_now, tr("Volume")));
                if volume.changed() {
                    self.apply_volume();
                }
                if volume.drag_stopped() {
                    self.save_prefs();
                }
                let (icon, hover) = if self.fullscreen {
                    (icons::Icon::ExitFullscreen, tr("Exit fullscreen (F)"))
                } else {
                    (icons::Icon::Fullscreen, tr("Fullscreen (F)"))
                };
                if icons::icon_button(ui, icon, hover, self.fullscreen, true).on_hover_text(hover).clicked() {
                    self.toggle_fullscreen(ui.ctx());
                }
                if self.video.is_some() {
                    if icons::icon_button(ui, icons::Icon::Rotate, tr("Rotate"), false, true).on_hover_text(tr("Rotate")).clicked() {
                        self.rotate(ui.ctx(), 1);
                    }
                    // A legenda é um grupo próprio (não da janela): respiro
                    // extra antes do CC para não colar no girar/fullscreen.
                    ui.add_space(8.0);
                    let cc_on = self.subtitles_on && self.subtitles.is_some();
                    let cc_hover = match (self.subtitles.as_ref(), &self.subtitle_source) {
                        (Some(_), SubtitleSource::Embedded { language, codec }) => {
                            format!("{}\n{} · {language} · {codec}", tr("Subtitles (S)"), tr("embedded"))
                        }
                        (Some(subs), _) => format!("{}\n{}", tr("Subtitles (S)"), subs.path),
                        (None, _) => tr("Subtitles (S)").to_owned(),
                    };
                    let cc_hover = if self.next_embedded().is_some() { format!("{cc_hover}\n{}", tr("Subtitle track (C)")) } else { cc_hover };
                    if icons::icon_button(ui, icons::Icon::Subtitles, tr("Subtitles (S)"), cc_on, self.subtitles.is_some())
                        .on_hover_text(cc_hover)
                        .clicked()
                    {
                        self.toggle_subtitles();
                    }
                }
                if self.audio_tracks.len() >= 2 {
                    self.audio_track_button(ui);
                }
            });
        });
        // Seek: durante o arrasto a UI manda; fora dele a posição vem do
        // relógio mestre (PositionHint). Antes o slider ficava com a largura
        // padrão do egui (100 pts) e aparecia como um slider órfão no canto.
        let dur = self.duration.max(0.0);
        let mut value = if self.scrubbing { self.scrub_value } else { self.position.clamp(0.0, dur) };
        let bar = ui
            .scope(|ui| {
                // `interact_size` vertical menor: o slider desenha uma trilha
                // fina no meio de 20 px e sobrava vão morto em cima/embaixo.
                ui.spacing_mut().interact_size.y = Self::SEEK_BAR_H;
                ui.spacing_mut().slider_width = ui.available_width().max(80.0);
                accent_fill(ui);
                ui.add_enabled(dur > 0.0, egui::Slider::new(&mut value, 0.0..=dur.max(0.001)).show_value(false).trailing_fill(true))
            })
            .inner;
        bar.widget_info(|| egui::WidgetInfo::slider(dur > 0.0, value, tr("Seek")));
        if bar.drag_started() {
            self.scrubbing = true;
        }
        if self.scrubbing {
            self.scrub_value = value;
        }
        if bar.drag_stopped() || (bar.changed() && !bar.dragged()) {
            self.scrubbing = false;
            self.seek_to(value);
        }
        // Retomar: só quando a posição salva vale a pena e ainda estamos antes
        // dela (passado o ponto, não há para onde voltar).
        if let Some(point) = self.resume_point() {
            ui.add_space(2.0);
            let hover = tr_fmt("Resume from {time}", &[("time", &fmt_time(point))]);
            if ghost(ui, tr("Resume from last position")).on_hover_text(hover).clicked() {
                self.resume_playback(point);
            }
        }
        if !self.status.is_empty() {
            ui.horizontal(|ui| {
                if self.status_warn {
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                    craft_icons::ui::image(ui, craft_icons::Icon::Warning).tint(ui.visuals().warn_fg_color).paint_at(ui, rect);
                }
                ui.add(egui::Label::new(egui::RichText::new(&self.status).small().weak()).truncate());
            });
        }
    }

    /// Mensagem i18n do tipo de erro (o detalhe técnico vai só pro stderr).
    fn error_text(&self, kind: engine::ErrorKind) -> &'static str {
        match kind {
            engine::ErrorKind::NoDevice => tr("No audio output device"),
            engine::ErrorKind::Open => tr("Could not open this file"),
            engine::ErrorKind::Unsupported => tr("Local Player does not play this file format"),
            engine::ErrorKind::UnsupportedSound => tr("Local Player does not play the sound format of this file"),
            engine::ErrorKind::Decode => tr("Decoding failed"),
            engine::ErrorKind::Seek => tr("This file cannot be seeked"),
            engine::ErrorKind::TooLarge => tr("This video is too large to play (over 8K)"),
            engine::ErrorKind::Engine => tr("The audio engine stopped"),
        }
    }

    /// Se a verificação do arranque roda: a opção de Configurações, ligada por padrão.
    fn wants_the_startup_update_check(prefs: &Prefs) -> bool {
        prefs.check_updates_at_startup
    }

    /// A verificação de atualização do arranque: só quando a pessoa não a desligou em Configurações
    /// (a manual continua lá). A decisão é uma função à parte porque chamá-la de verdade dispara uma
    /// consulta de rede, que teste não faz.
    fn check_updates_at_start(&mut self, ctx: &egui::Context) {
        if Self::wants_the_startup_update_check(&self.prefs) {
            self.updater.check_at_start(ctx);
        }
    }

    /// Verifica atualizações agora (botão "Verificar atualizações").
    /// O resultado sai na linha de status (nada encontrado/erro); release
    /// nova abre o prompt do próprio updater.
    fn check_updates(&mut self, ctx: &egui::Context) {
        // // local-player-rs: check manual deixa no log o provider TLS em uso
        // (`tls_provider=pure`) antes da linha de início.
        self.session.update_check_started();
        self.update_failure_logged = false;
        self.updater.check_now(ctx);
    }
}

impl Drop for PlayerApp {
    fn drop(&mut self) {
        // Sessão sempre consistente, mesmo fechando no meio da faixa.
        self.save_everything();
        // Fecha o log automático (sem playback, não há arquivo para fechar).
        self.session.end();
    }
}

impl PlayerApp {
    /// What the player does whether or not there is a window to see: with it minimized `eframe` calls nothing else, and the
    /// playlist goes on, the positions are saved and the control channel answers. Nothing here draws or reads the input
    /// of the person.
    fn step(&mut self, ctx: &egui::Context) {
        if self.quit {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        // Canal de controle (`--control PORT`): responde o que o agente pediu, com o estado da janela.
        self.pump_control(ctx);
        // Instrumentação permanente: taxas/cadência e o CSV de LOCALPLAYER_STATS.
        self.metrics.tick(Instant::now());
        // Log automático: pressão de memória (amostra a cada 5 s).
        self.session.check_rss();
        // Update (craft_update): bombeia o check/instalação que rodam fora
        // da UI thread.
        self.updater.tick(ctx);
        // Seletor nativo (src/pickers.rs): consome a resposta que chegou da
        // thread (ela acorda este frame com request_repaint).
        for picked in self.pickers.take() {
            match picked {
                pickers::Picked::File(p) => self.add_files(vec![p], false),
                pickers::Picked::Folder(dir) => self.list_folder(dir.display().to_string()),
                pickers::Picked::Subtitle(p) => self.load_subtitle_file(&p),
            }
        }
        self.note_visibility(ctx.input(|i| i.viewport().visible() == Some(false)));

        // Motor: drena eventos (posição, fim de faixa, erros) e, se a faixa
        // tem vídeo, escolhe o frame devido pelo relógio mestre.
        for ev in self.engine.poll() {
            self.handle_engine_event(ev);
        }
        self.pump_video(ctx);
        // A legenda, lida em thread própria (chega alguns frames depois do VideoOpened).
        self.poll_subtitles(ctx);

        // Resume: a cada 5 s de playback, numa thread (o flush de um disco lento seria um quadro atrasado aqui).
        if self.transport.is_playing() && self.last_resume_save.elapsed() >= Duration::from_secs(5) {
            self.last_resume_save = Instant::now();
            self.remember_current();
            if let Err(e) = self.resume.save_soon() {
                self.log_a_save(Err(e));
            }
        }
        if let Some(saved) = self.resume.saved_since() {
            self.log_a_save(saved);
        }

        // Check pedido ("Verificar atualizações"): nada encontrado/erro vira
        // linha de status; release nova abre o prompt do updater lá embaixo.
        match self.updater.status().clone() {
            // Com as Configurações abertas o resultado aparece nelas (shell.rs), não na linha de status; a falha
            // entra no log da sessão do mesmo jeito, uma vez.
            craft_update::updater::Status::Failed(e) if self.settings_open => {
                if !std::mem::replace(&mut self.update_failure_logged, true) {
                    self.session.update_check_failed(&e);
                }
            }
            _ if self.settings_open => {}
            craft_update::updater::Status::UpToDate => {
                self.status = tr("You are on the newest version.").into();
                self.status_warn = false;
                self.updater.dismiss_status();
            }
            craft_update::updater::Status::Failed(e) => {
                // // local-player-rs: falha de check entra no log junto com o
                // provider TLS que estava em uso (pure = caminho único).
                self.session.update_check_failed(&e);
                self.status = e;
                self.status_warn = true;
                self.updater.dismiss_status();
            }
            _ => {}
        }

        // Listagem de "+ pasta" chegou (rodou fora da UI thread).
        self.drain_listings(ctx);
        self.wake_again(ctx);
    }

    /// The window was minimized, or is back. Nobody sees the picture meanwhile, and none is decoded.
    fn note_visibility(&mut self, hidden: bool) {
        if std::mem::replace(&mut self.hidden, hidden) == hidden {
            return;
        }
        let Some(video) = self.video.as_mut() else { return };
        let now = self.engine.position_now();
        video.watch(!hidden, now);
        self.video_frames.clear();
        self.last_video_pts = now;
        // Paused, nothing else would repaint for the picture that is on its way.
        self.seek_preview_until = Some(Instant::now() + Duration::from_millis(800));
    }

    /// When the next frame is due.
    fn wake_again(&self, ctx: &egui::Context) {
        // Cadência de repaint: com vídeo, acorda quando o próximo frame vence
        // (não a 120 Hz fixos: repaint à toa compete com o decode pela CPU e
        // pela GPU — H3). Áudio puro a 10 Hz basta para a barra de seek.
        if self.hidden {
            if self.transport.is_playing() || self.opening.is_some() {
                // The next track starts as soon as with the window on the screen.
                ctx.request_repaint_after(Duration::from_millis(100));
            } else if self.idx.is_some() {
                ctx.request_repaint_after(Duration::from_secs(1));
            }
            return;
        }
        let previewing = self.seek_preview_until.is_some_and(|t| Instant::now() < t);
        if self.transport.is_playing() {
            if self.video.is_some() {
                let clock = self.engine.position_now();
                let wait_ms = match self.video_frames.front() {
                    Some(next) => ((next.pts - clock) * 1_000.0).clamp(4.0, 50.0) as u64,
                    // Fila vazia: acorda cedo para drenar o canal do decode.
                    None => 8,
                };
                ctx.request_repaint_after(Duration::from_millis(wait_ms));
            } else {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        } else if previewing {
            // Seek em pausa: repinta uns frames para o frame parado aparecer.
            ctx.request_repaint_after(Duration::from_millis(16));
        } else if self.idx.is_some() {
            // Parado/pausado com faixa aberta: um frame a cada 250 ms garante
            // que os eventos de comando do motor (play/stop/erro) cheguem à UI
            // mesmo sem interação do usuário.
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    /// The window: the keys, the files dropped on it and everything drawn. [`Self::step`] came before, here and in the UI
    /// tests.
    fn frame(&mut self, ui: &mut egui::Ui) {
        let ctx = &ui.ctx().clone();
        self.metrics.note_repaint();
        // Atividade do usuário e atalhos (F fullscreen, R/Shift+R rotação,
        // Espaço play/pause, M mute, ←/→ ±5 s).
        self.note_activity(ctx);
        self.handle_shortcuts(ctx);

        // Drag & drop de arquivos.
        let mut dropped: Vec<std::path::PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|d| d.path().to_path_buf()).collect());
        if !dropped.is_empty() {
            if self.video.is_some() {
                // A subtitle dropped on a playing video is loaded over it (not a playlist entry).
                for file in dropped.extract_if(.., |f| subtitle::is_subtitle(f)) {
                    self.load_subtitle_file(&file);
                }
            }
            self.add_files(dropped, false);
        }

        // Em fullscreen a janela é só vídeo (os controles viram um overlay
        // flutuante embaixo); sem interação recente, até os painéis somem.
        let overlay = self.settings_open || self.palette.is_open() || ctx.memory(|m| m.top_modal_layer()).is_some();
        let hide_chrome =
            !overlay && self.video.is_some() && self.transport.is_playing() && self.last_activity.elapsed() >= Duration::from_millis(2500);
        // Controles escondidos = cursor escondido junto (a seta parada sobre a
        // imagem entrega que a UI está lá). Qualquer movimento/tecla repõe os dois.
        if hide_chrome {
            ctx.set_cursor_icon(egui::CursorIcon::None);
        }

        if !self.fullscreen && !hide_chrome {
            egui::containers::Panel::top("topo").show(ui, |ui| {
                ui.horizontal(|ui| {
                    // O título e o nome do arquivo só com largura (a titlebar já identifica o app); o nome corta
                    // com reticências antes de chegar nos botões da suíte, que ocupam ~110 pts à direita.
                    let room = ui.available_width() - 120.0;
                    if room >= 120.0 {
                        ui.allocate_ui_with_layout(
                            egui::vec2(room, ui.spacing().interact_size.y),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.strong(APP.name);
                                ui.add(egui::Label::new(egui::RichText::new(&self.now).small().weak()).truncate());
                            },
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        self.shell_buttons(ui);
                    });
                });
            });
        }

        if !hide_chrome && !self.fullscreen {
            egui::containers::Panel::bottom("controles").show(ui, |ui| self.controls_panel(ui));

            // Playlist: painel inferior com a altura do CONTEÚDO (um item deixa
            // o painel do tamanho da linha + respiro, sem buraco). Muitas
            // linhas: cap de [`PLAYLIST_MAX_ROWS`] e a lista rola dentro.
            //
            // **Resize manual:** arrastar a borda superior troca o "altura do
            // conteúdo" por uma altura fixa (`Playlist::panel_height`, salva no
            // `playlist.json`) e a lista passa a preencher o painel rolando
            // dentro. O `PanelState` do egui é limpo a cada frame, e quem manda
            // é o `default_size`: a altura do conteúdo ou, em modo manual, a
            // salva. Sem isso o estado persistido
            // (do tamanho anterior) venceria o default e o painel voltaria
            // sozinho depois do arrasto.
            let panel_id = ui.scope_id().with("playlist");
            let resize_id = panel_id.with("__resize");
            let manual = self.playlist.panel_height;
            ui.ctx().data_mut(|d| d.remove::<egui::PanelState>(panel_id));
            let rows = self.playlist.files.len().clamp(1, PLAYLIST_MAX_ROWS);
            let spacing_y = ui.spacing().item_spacing.y;
            let auto_list_h = rows as f32 * PLAYLIST_ROW_H + rows.saturating_sub(1) as f32 * spacing_y;
            let max_h = (ui.available_height() * 0.7).max(PLAYLIST_MIN_H);
            let header_h = (ui.text_style_height(&egui::TextStyle::Button) + 2.0 * ui.spacing().button_padding.y).max(ui.spacing().interact_size.y);
            let margin = egui::Frame::side_top_panel(ui.style()).total_margin().sum().y;
            let auto_h = margin + header_h + spacing_y + auto_list_h + PLAYLIST_BREATHING;
            let panel = egui::containers::Panel::bottom("playlist")
                .resizable(true)
                .min_size(PLAYLIST_MIN_H)
                .max_size(max_h)
                .default_size(clamp_playlist_height(manual.unwrap_or(auto_h), max_h));
            let shown = panel.show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.strong(tr("Items"));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(format!("+ {}", tr("Add file"))).clicked() {
                            // Seletor nativo; a resposta chega num frame
                            // posterior (src/pickers.rs). Cancelar = silêncio.
                            self.add_file(ui.ctx());
                        }
                        if ui.button(format!("+ {}", tr("Add folder"))).clicked() {
                            self.add_folder(ui.ctx());
                        }
                        if ui.add_enabled(!self.playlist.files.is_empty(), egui::Button::new(tr("Clear"))).clicked() {
                            self.clear_playlist();
                        }
                    });
                });
                // A lista preenche o espaço que sobra (e rola dentro dele).
                let list_h = (ui.available_height() - PLAYLIST_BREATHING).max(PLAYLIST_ROW_H);
                egui::ScrollArea::vertical().max_height(list_h).auto_shrink([false, manual.is_none()]).show_viewport(ui, |ui, view| {
                    let step = PLAYLIST_ROW_H + ui.spacing().item_spacing.y;
                    let total = self.playlist.files.len();
                    ui.set_height((step * total as f32 - ui.spacing().item_spacing.y).max(0.0));
                    let rows = rows_in_view(view.y_range(), step, total);
                    let top = ui.max_rect().top();
                    let drawn = egui::Rect::from_x_y_ranges(ui.max_rect().x_range(), top + rows.start as f32 * step..=top + rows.end as f32 * step);
                    ui.scope_builder(egui::UiBuilder::new().max_rect(drawn), |ui| {
                        // Each row keeps its id when the list scrolls.
                        ui.skip_ahead_auto_ids(rows.start);
                        for i in rows {
                            let name = file_name(&self.playlist.files[i]);
                            let is_now = self.idx == Some(i);
                            if playlist_row(ui, &name, is_now, &self.playlist.files[i]).clicked() {
                                self.error_streak = 0;
                                self.select(i);
                            }
                        }
                    });
                });
                ui.add_space(PLAYLIST_BREATHING);
            });
            // O arrasto da borda é do próprio `Panel`; aqui só latchamos a
            // altura resultante. Grava no json apenas ao soltar (nada de write
            // por frame de arrasto). Duplo-clique na alça volta para a altura
            // automática (acompanha o conteúdo), sem precisar editar o json.
            if let Some(resize) = ui.ctx().read_response(resize_id) {
                if resize.double_clicked() {
                    self.playlist.panel_height = None;
                    self.save_playlist();
                } else if resize.dragged() || resize.drag_stopped() {
                    let h = clamp_playlist_height(shown.response.rect.height(), max_h);
                    self.playlist.panel_height = Some(h);
                    if resize.drag_stopped() {
                        self.save_playlist();
                    }
                }
            }
        }

        // Centro: vídeo (paint callback wgpu) ou a dica de áudio/playlist.
        let mut central = egui::Rect::NOTHING;
        egui::CentralPanel::default().show(ui, |ui| {
            central = ui.max_rect();
            if self.video.is_some() {
                self.show_video(ui);
            } else {
                ui.centered_and_justified(|ui| {
                    if self.idx.is_some() {
                        ui.vertical(|ui| {
                            ui.label(egui::RichText::new(&self.now).heading());
                            if let Some(since) = self.opening {
                                // A large MPEG is read to the end before it plays; most files open before this shows.
                                if since.elapsed() >= OPENING_SHOWS {
                                    ui.label(egui::RichText::new(tr("Opening…")).weak());
                                }
                            } else if self.transport != engine::Transport::Stopped {
                                // A film that ended has no picture either.
                                ui.label(egui::RichText::new(tr("Audio only")).weak());
                            }
                        });
                    } else {
                        ui.label(egui::RichText::new(tr("Drag media here or pick from the playlist")).weak());
                    }
                });
            }
        });

        // Chrome interno (topo + controles + playlist): diferença entre a janela
        // inteira e a área central medida acima. Só com os painéis na tela —
        // escondidos por inatividade ou em fullscreen a medida não vale, e o
        // resize 1:1 usa a última medida válida.
        if !hide_chrome
            && !self.fullscreen
            && let Some(inner) = ctx.input(|i| i.viewport().inner_rect)
        {
            let chrome = inner.size() - central.size();
            if chrome.x >= 0.0 && chrome.y > 0.0 {
                self.chrome = chrome;
            }
        }
        // Ajuste 1:1 agendado pela abertura da faixa, agora com o chrome medido.
        self.pump_window_fit(ctx);

        // Fullscreen: controles flutuantes por cima do vídeo (somem com a
        // inatividade, voltam com mouse/tecla).
        if self.fullscreen && !hide_chrome {
            egui::Area::new(egui::Id::unique("controles-fullscreen")).anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -24.0)).show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_width(520.0);
                    self.controls_panel(ui);
                });
            });
        }

        self.settings_modal(ctx);
        self.palette_ui(ctx);

        // The update card, over everything.
        self.update_step(ctx, Updater::show_if);
        // Again: a key or a button may have started something.
        self.wake_again(ctx);
    }
}

impl eframe::App for PlayerApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.step(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.frame(ui);
    }

    fn on_session_end(&mut self, ending: &eframe::SessionEnding) {
        self.before_the_session_ends(ending.phase);
    }
}

// ── botões de linha ──────────────────────────────────────────────────────

/// Quanto do texto do tema entra no texto apagado dos ghost buttons.
const MUTED_ALPHA: f32 = 0.7;

/// Cores derivadas do tema vigente, pro que sobrou de diálogo: os ghost
/// buttons.
#[derive(Clone, Copy)]
struct Skin {
    muted: egui::Color32,
    /// Lavagem de hover (ghost buttons).
    hover: egui::Color32,
}

impl Skin {
    fn of(ui: &egui::Ui) -> Self {
        Self::from_visuals(ui.visuals())
    }

    fn from_visuals(v: &egui::Visuals) -> Self {
        let text = v.override_text_color.unwrap_or(v.widgets.noninteractive.fg_stroke.color);
        Self {
            muted: text.gamma_multiply(MUTED_ALPHA),
            hover: if v.dark_mode { egui::Color32::from_white_alpha(18) } else { egui::Color32::from_black_alpha(14) },
        }
    }
}

/// A parte já percorrida dos sliders (volume e busca) em accent cheio: a lavagem translúcida de seleção é clara
/// demais para um preenchimento sem texto por cima.
fn accent_fill(ui: &mut egui::Ui) {
    let accent = ui.visuals().selection.stroke.color;
    ui.visuals_mut().selection.bg_fill = accent;
}

/// Ação de linha: transparente até o hover (o "ghost button" do local-pdf).
fn ghost(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let skin = Skin::of(ui);
    let font = egui::TextStyle::Button.resolve(ui.style());
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, skin.muted);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(galley.size().x + 14.0, 24.0), egui::Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));
    if resp.hovered() {
        ui.painter().rect_filled(rect, egui::CornerRadius::same(6), skin.hover);
    }
    let pos = rect.center() - galley.size() / 2.0;
    ui.painter().galley(pos, galley, skin.muted);
    resp
}

/// Altura de uma linha da playlist (mesma de [`playlist_row`]).
const PLAYLIST_ROW_H: f32 = 22.0;
/// Linhas visíveis antes de a lista rolar dentro do painel (~4 linhas: abre
/// pasta sem tomar a tela). Depois de um resize manual quem manda é a altura
/// escolhida pelo usuário (`Playlist::panel_height`).
const PLAYLIST_MAX_ROWS: usize = 4;
/// Respiro embaixo da lista (o painel encosta na barra de controles).
const PLAYLIST_BREATHING: f32 = 6.0;
/// Menor altura que o painel da playlist aceita num resize manual: cabeçalho
/// (rótulo + botões) + uma linha. Abaixo disso não sobra nada legível.
const PLAYLIST_MIN_H: f32 = 56.0;

/// Altura de um painel de playlist redimensionado à mão, presa entre o mínimo
/// legível e o teto da janela. Valor inválido (json editado à mão) cai no
/// mínimo em vez de virar NaN no layout.
fn clamp_playlist_height(height: f32, max_h: f32) -> f32 {
    let lo = PLAYLIST_MIN_H.min(max_h);
    let hi = max_h.max(lo);
    if height.is_finite() { height.clamp(lo, hi) } else { lo }
}

/// The rows of a list of `total`, one every `step` points, to draw when `view` is what shows of it: those in it, and one
/// more on each side for the Tab key to go to. A folder may have tens of thousands of files, and drawing them all took
/// longer than a frame.
fn rows_in_view(view: egui::Rangef, step: f32, total: usize) -> std::ops::Range<usize> {
    let first = ((view.min / step).floor().max(0.0) as usize).saturating_sub(1).min(total);
    let last = ((view.max / step).ceil().max(0.0) as usize).saturating_add(1);
    first..last.clamp(first, total)
}

/// Linha da playlist: largura toda, altura fixa e o par hover/seleção do tema
/// (mesmo tratamento de lista dos irmãos, com o caminho completo no tooltip).
fn playlist_row(ui: &mut egui::Ui, name: &str, selected: bool, path: &str) -> egui::Response {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, PLAYLIST_ROW_H), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), selected, name));
    let visuals = ui.visuals();
    let fill = if selected {
        visuals.selection.bg_fill
    } else if response.hovered() {
        visuals.widgets.hovered.weak_bg_fill
    } else {
        egui::Color32::TRANSPARENT
    };
    if fill != egui::Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, visuals.widgets.inactive.corner_radius, fill);
    }
    let color = if selected { visuals.strong_text_color() } else { visuals.text_color() };
    let galley = ui.painter().layout_no_wrap(name.to_owned(), egui::TextStyle::Button.resolve(ui.style()), color);
    let pos = egui::pos2(rect.left() + 6.0, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(pos, galley, color);
    if response.has_focus() {
        ui.painter().rect_stroke(rect, visuals.widgets.inactive.corner_radius, visuals.selection.stroke, egui::StrokeKind::Inside);
    }
    if response.gained_focus() {
        // The Tab key goes on through the whole list.
        response.scroll_to_me(None);
    }
    response.on_hover_text(path)
}

/// Nome do arquivo para exibição (fallback: o caminho inteiro).
fn file_name(path: &str) -> String {
    std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string())
}

/// Progresso mínimo que vale retomar (10 s) e a folga até o fim (30 s).
const RESUME_MIN_SECS: f64 = 10.0;
const RESUME_END_SECS: f64 = 30.0;

/// Posição salva digna de "Retomar": pelo menos [`RESUME_MIN_SECS`] de faixa
/// ouvida e pelo menos [`RESUME_END_SECS`] antes do fim (retomar quase no fim
/// não faz sentido). Duração desconhecida ou inválida não convida a retomar.
fn resumable(saved: f64, duration: f64) -> Option<f64> {
    if !saved.is_finite() || !duration.is_finite() || duration <= 0.0 {
        return None;
    }
    (saved >= RESUME_MIN_SECS && saved <= duration - RESUME_END_SECS).then_some(saved)
}

/// What to save for a file that is at `position`, when `saved` is what it has. Near the end (or past it) the next time
/// starts again. In the first seconds, too few to be offered back, a place already saved stays: opening a film and
/// stopping at once, or a disk that goes away as it opens, is not watching it from the start again.
fn place_to_remember(position: f64, duration: f64, saved: Option<f64>) -> Option<f64> {
    if duration > 0.0 && position > duration - 3.0 {
        return Some(0.0);
    }
    let kept = position < RESUME_MIN_SECS && saved.is_some_and(|saved| saved >= RESUME_MIN_SECS);
    (!kept).then_some(position)
}

/// Onde o play abre a faixa: **sempre do começo** por padrão — retomar é uma
/// ação explícita (`use_resume`) e só vale se a posição salva for `resumable`.
fn open_position(use_resume: bool, saved: Option<f64>, duration: f64) -> f64 {
    match saved {
        Some(saved) if use_resume => resumable(saved, duration).unwrap_or(0.0),
        _ => 0.0,
    }
}

/// "m:ss" (ou "h:mm:ss" acima de 1 h); duração desconhecida = 0:00.
fn fmt_time(secs: f64) -> String {
    if !secs.is_finite() || secs <= 0.0 {
        return "0:00".into();
    }
    let total = secs.round() as u64;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// The bar's clock: the position padded to the width of the duration, so it never jumps while it
/// plays and takes no more room than the duration needs (the old fixed 8-column padding left a wide
/// gap that the audio-track button needs at the narrowest window).
fn clock_text(position: f64, duration: f64) -> String {
    let total = fmt_time(duration);
    format!("{:>width$} / {total}", fmt_time(position), width = total.len())
}

/// Cor RGB do parse de legenda para o `Color32` do egui.
fn rgb(c: [u8; 3]) -> egui::Color32 {
    egui::Color32::from_rgb(c[0], c[1], c[2])
}

/// Pixels de EXIBIÇÃO do vídeo: proporção de pixel (PAR, anamórfico) aplicada
/// antes da rotação do usuário; `0` em qualquer eixo = sem tamanho conhecido.
///
/// É a base do resize 1:1 da janela — a resolução do container não é o que a
/// tela mostra (720×576 com PAR 4:3 ocupa 960×576; 1080p girado ocupa
/// 1080×1920).
fn window_video_px(width: u32, height: u32, par: (u32, u32), rotation: u8) -> (u32, u32) {
    if width == 0 || height == 0 {
        return (0, 0);
    }
    let (n, d) = par;
    let disp_w = if n > 0 && d > 0 && n != d {
        // `as` de f64 satura em u32 (sem panic) e o `.max(1)` cobre arredondar a zero.
        ((f64::from(width) * f64::from(n) / f64::from(d)).round() as u32).max(1)
    } else {
        width
    };
    if rotation % 2 == 1 { (height, disp_w) } else { (disp_w, height) }
}

/// Texto do overlay da tecla D: uma linha por grupo, colunas de largura fixa.
///
/// Unidade por linha (todo campo de tempo em ms; fps e Hz separados) e
/// `pos`/`dura` com o relógio mestre contra a duração da faixa — diagnóstico
/// sem virar planilha embaralhada.
fn stats_text(s: &metrics::Snapshot, position: f64, duration: f64, hdr: Option<&str>, pipeline: Option<&str>) -> String {
    let mut rows: Vec<(&str, Vec<String>)> = Vec::new();
    if let Some(t) = &s.track {
        rows.push((
            "track",
            vec![
                t.video_codec.clone().unwrap_or_else(|| "-".into()),
                format!("{}x{}", t.width, t.height),
                format!("{:.3} fps", t.fps),
                t.container.clone(),
                t.pixel_format.clone().unwrap_or_else(|| "-".into()),
            ],
        ));
        rows.push((
            "audio",
            vec![
                t.audio_codec.clone().unwrap_or_else(|| "no audio".into()),
                format!("{:.2} Mb/s", t.bitrate.map_or(0.0, |b| b as f64 / 1e6)),
                format!("file {:.0} MB", t.file_size.map_or(0.0, |b| b as f64 / (1024.0 * 1024.0))),
            ],
        ));
    }
    // Só HDR: em SDR a linha não existe (overlay idêntico ao de antes).
    if let Some(hdr) = hdr {
        rows.push(("hdr", vec![hdr.to_owned()]));
    }
    // Caminho de amostra do último upload (8/10 bits → R8/R16Unorm).
    if let Some(pipeline) = pipeline {
        rows.push(("pipeline", vec![pipeline.to_owned()]));
    }
    rows.push(("hwdec", vec![s.hw.summary(), format!("{} frames", s.hw.frames)]));
    // Sem duração do motor, a do container serve; posição pode passar do fim
    // por um frame (o relógio mestre corre antes do `TrackEnded`).
    let total = if duration > 0.0 { duration } else { s.track.as_ref().map_or(0.0, |t| t.duration) };
    let percent = if total > 0.0 { (position / total * 100.0).clamp(0.0, 100.0) } else { 0.0 };
    rows.push(("pos", vec![format!("{} / {}", fmt_time(position), fmt_time(total)), format!("{percent:.1}%")]));
    rows.push(("decode", vec![format!("{:5.1} fps", s.decode_fps)]));
    rows.push((
        "latency",
        vec![format!("avg {:6.2} ms", s.decode_avg_ms), format!("p95 {:6.2} ms", s.decode_p95_ms), format!("max {:6.2} ms", s.decode_max_ms)],
    ));
    rows.push((
        "present",
        vec![
            format!("{:5.1} fps", s.display_fps),
            format!("shown {}", s.presented),
            format!("drop {} (late {})", s.dropped, s.dropped_late),
            format!("ring {}", s.ring_depth),
        ],
    ));
    rows.push(("late", vec![format!("{:+.0} ms", s.late_ms)]));
    rows.push((
        "upload",
        vec![format!("{:5.2} ms", s.upload_ms), format!("avg {:5.2} ms", s.upload_avg_ms), format!("max {:5.2} ms", s.upload_max_ms)],
    ));
    rows.push(("repaint", vec![format!("{:5.1} ms", s.repaint_ms), format!("{:.1} Hz", s.repaint_fps)]));
    rows.push(("memory", vec![format!("rss {:.0} MB", s.rss_mb), format!("peak {:.0} MB", s.rss_peak_mb), format!("cache {:.1} MB", s.cache_mb)]));
    stats_table(&rows)
}

/// Tabela monoespaçada: rótulo numa coluna, células alinhadas pela maior de
/// cada coluna. Sem espaços sobrando no fim das linhas.
fn stats_table(rows: &[(&str, Vec<String>)]) -> String {
    use std::fmt::Write as _;
    let label_w = rows.iter().map(|(label, _)| label.chars().count()).max().unwrap_or(0) + 2;
    let columns = rows.iter().map(|(_, cells)| cells.len()).max().unwrap_or(0);
    let mut widths = vec![0usize; columns];
    for (_, cells) in rows {
        for (i, cell) in cells.iter().enumerate() {
            widths[i] = widths[i].max(cell.chars().count());
        }
    }
    let mut out = String::new();
    for (label, cells) in rows {
        let _ = write!(out, "{label:<label_w$}");
        for (i, cell) in cells.iter().enumerate() {
            let _ = write!(out, "{cell}");
            if i + 1 < cells.len() {
                for _ in 0..widths[i].saturating_sub(cell.chars().count()) {
                    out.push(' ');
                }
                out.push_str("  ");
            }
        }
        out.push('\n');
    }
    let used = out.trim_end().len();
    out.truncate(used);
    out
}

fn list_media(dir: &str) -> Result<Vec<String>, String> {
    let mut files: Vec<String> = std::fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .flatten()
        .filter(|e| is_playable(&e.path()))
        .map(|e| e.path().display().to_string())
        .collect();
    files.sort_by_key(|f| f.to_lowercase());
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only what shows of the list is drawn, and one more on each side.
    #[test]
    fn only_the_rows_in_view_are_drawn() {
        let rows = |min: f32, max: f32, total| rows_in_view(egui::Rangef::new(min, max), 25.0, total);
        assert_eq!(rows(0.0, 100.0, 50_000), 0..5);
        assert_eq!(rows(1000.0, 1100.0, 50_000), 39..45);
        assert_eq!(rows(0.0, 100.0, 3), 0..3);
        assert_eq!(rows(500.0, 600.0, 3), 3..3, "the list got shorter");
        assert_eq!(rows(-10.0, 100.0, 0), 0..0);
        assert_eq!(rows(f32::NAN, f32::NAN, 9), 0..1);
        assert_eq!(rows(0.0, f32::INFINITY, 9), 0..9);
    }

    /// The copy of the app that tries the OpenGL driver runs `main` down to that line, so nothing may come before it.
    #[test]
    fn main_answers_the_opengl_probe_first() {
        assert_eq!(craft_platform::graphics::main_answers_first(include_str!("main.rs")), Ok(()));
    }

    /// Every line of the message of a window that never opens is in both catalogs.
    #[test]
    fn the_message_of_a_window_that_never_opens_is_translated() {
        for code in i18n::LANGUAGES {
            i18n::set_language(code);
            let _ = FailureText::default().translated(|source| {
                assert!(code == "en" || i18n::tr_text(source) != source, "{code}: no translation of {source:?}");
                String::new()
            });
        }
        i18n::set_language("en");
    }

    /// The language of the settings holds before there is a window, for that message and for the first frame, and
    /// the automatic one is the system's. The record goes to the settings folder, and nowhere without one.
    #[test]
    fn the_window_opens_in_the_language_of_the_settings() {
        let folder = scratch::folder("opening");
        let probe = craft_platform::graphics::answer_opengl_probe;
        let system = i18n::resolve(i18n::AUTO);
        let prefs = |code: &str| Prefs { language: code.into(), ..Prefs::default() };
        for (code, title) in [("pt-br", "O {app} não abriu"), ("es", "{app} no se abrió"), ("en", "{app} could not start")] {
            let launch = format!("{:?}", opening(probe(), &prefs(code), &folder, true));
            for part in [title, "graphics.log", "OpenGlProbe", "automated: true"] {
                assert!(launch.contains(part), "{code}: no {part:?} in {launch}");
            }
            if i18n::resolve(code) == system {
                let auto = format!("{:?}", opening(probe(), &prefs(i18n::AUTO), &folder, false));
                assert!(auto.contains(title) && auto.contains("automated: false"), "{auto}");
            }
        }
        let relative = format!("{:?}", opening(probe(), &Prefs::default(), std::path::Path::new("local-player-rs"), false));
        assert!(!relative.contains("graphics.log"), "{relative}");
        i18n::set_language("en");
    }

    /// When no window opens, `Launch` drops what would have made the app, and the control channel closes with it: the
    /// token file goes.
    #[test]
    fn a_window_that_never_opens_takes_the_token_file_along() {
        let tmp = craft_mcp::control_auth::testing::TestTokenDir::new("no-window").expect("temp folder");
        let limits = craft_mcp::control_auth::AuthLimits::default();
        let control = automation::control::Control::start_with(0, limits, |listener| tmp.establish(listener, None)).expect("a free port");
        let file = control.token_file().expect("a generated token").to_path_buf();
        let creator = creator(Start {
            folder: scratch::folder("no-window"),
            store: Store::open(scratch::folder("no-window").join("config.json")),
            args: Vec::new(),
            metrics: Arc::new(metrics::Metrics::new()),
            control: Some(control),
            roots: None,
        });
        assert!(file.is_file());
        drop(creator);
        assert!(!file.exists());
    }

    /// The clock is as wide as the duration: no jump while the position grows, no padding beyond it.
    #[test]
    fn relogio_na_largura_da_duracao() {
        assert_eq!(clock_text(22.0, 245.0), "0:22 / 4:05");
        assert_eq!(clock_text(5.0, 3700.0), "   0:05 / 1:01:40");
        assert_eq!(clock_text(3599.0, 3700.0).len(), clock_text(5.0, 3700.0).len());
        assert_eq!(clock_text(75.0, 0.0), "1:15 / 0:00", "unknown duration: the position is not cut");
    }

    /// Colunas de largura fixa: o início de cada célula casa entre as linhas e
    /// nenhuma linha termina com espaço.
    #[test]
    fn tabela_de_stats_alinha_colunas() {
        let rows = [
            ("a", vec!["1".to_owned(), "xx".to_owned()]),
            ("bbb", vec!["22".to_owned(), "y".to_owned()]),
            ("cc", vec!["333".to_owned(), "zzz".to_owned()]),
        ];
        let text = stats_table(&rows);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3, "{text}");
        assert_eq!(lines[0].find("xx"), lines[1].find("y"), "{text}");
        assert_eq!(lines[0].find("xx"), lines[2].find("zzz"), "{text}");
        assert!(lines[0].starts_with("a    "), "{text:?}");
        for line in &lines {
            assert!(!line.ends_with(' '), "{line:?}");
        }
    }

    /// A linha `pos/dura` existe mesmo sem faixa aberta e usa o relógio do
    /// player quando a duração do motor é conhecida.
    #[test]
    fn overlay_mostra_pos_e_duracao() {
        let snapshot = metrics::Snapshot::default();
        let text = stats_text(&snapshot, 65.0, 130.0, None, None);
        assert!(text.contains("pos"), "{text}");
        assert!(text.contains("1:05 / 2:10"), "{text}");
        assert!(text.contains("50.0%"), "{text}");
        // Sem duração não inventa percentual.
        let text = stats_text(&snapshot, 5.0, 0.0, None, None);
        assert!(text.contains("0:05 / 0:00"), "{text}");
        assert!(text.contains("0.0%"), "{text}");
    }

    /// O overlay ganha a linha do hwdec com o decoder em uso (MF vs SW).
    #[test]
    fn overlay_mostra_hwdec() {
        let snapshot = metrics::Snapshot {
            hw: metrics::HwUsage { mode: metrics::HwMode::Hardware, backend: Some("Media Foundation"), frames: 12, ..Default::default() },
            ..Default::default()
        };
        let text = stats_text(&snapshot, 0.0, 0.0, None, None);
        assert!(text.contains("hwdec"), "{text}");
        assert!(text.contains("Media Foundation · hardware"), "{text}");
        assert!(text.contains("12 frames"), "{text}");
        assert!(!text.contains("hdr"), "SDR não ganha linha de HDR: {text}");
    }

    /// Com HDR ativo o overlay ganha a linha do operador (e some em SDR).
    #[test]
    fn overlay_mostra_tonemap_hdr() {
        let snapshot = metrics::Snapshot::default();
        let text = stats_text(&snapshot, 0.0, 0.0, Some("pq -> sdr bt2390 (1000 nits)"), None);
        assert!(text.contains("hdr"), "{text}");
        assert!(text.contains("pq -> sdr bt2390 (1000 nits)"), "{text}");
        let sdr = stats_text(&snapshot, 0.0, 0.0, None, None);
        assert!(!sdr.contains("hdr"), "{sdr}");
    }

    /// O overlay mostra o pixfmt do container e o caminho de amostra do último
    /// upload (é a instrumentação do pipeline de 10 bits).
    #[test]
    fn overlay_mostra_pixfmt_e_pipeline() {
        let snapshot = metrics::Snapshot {
            track: Some(metrics::TrackInfo {
                container: "matroska".into(),
                video_codec: Some("hevc".into()),
                pixel_format: Some("YUV 4:2:0 10-bit".into()),
                width: 1920,
                height: 1080,
                fps: 23.976,
                ..Default::default()
            }),
            ..Default::default()
        };
        let text = stats_text(&snapshot, 0.0, 0.0, None, Some("10-bit yuv -> r16unorm"));
        assert!(text.contains("YUV 4:2:0 10-bit"), "{text}");
        assert!(text.contains("10-bit yuv -> r16unorm"), "{text}");
    }

    /// O resize da playlist prende a altura entre o mínimo legível e o teto da
    /// janela; valor inválido cai no mínimo (não vira NaN no layout).
    #[test]
    fn altura_da_playlist_respeita_limites() {
        assert_eq!(clamp_playlist_height(200.0, 400.0), 200.0);
        assert_eq!(clamp_playlist_height(10.0, 400.0), PLAYLIST_MIN_H);
        assert_eq!(clamp_playlist_height(9999.0, 400.0), 400.0);
        assert_eq!(clamp_playlist_height(f32::NAN, 400.0), PLAYLIST_MIN_H);
        // janela menor que o mínimo: o teto manda (nunca min > max).
        assert_eq!(clamp_playlist_height(200.0, 30.0), 30.0);
    }

    /// O botão "Retomar" só aparece fora das bordas: pelo menos 10 s de faixa
    /// ouvida e pelo menos 30 s antes do fim.
    #[test]
    fn retomar_so_vale_fora_das_bordas() {
        // Começo: menos de 10 s não vale retomar.
        assert_eq!(resumable(9.9, 3600.0), None);
        assert_eq!(resumable(0.0, 3600.0), None);
        assert_eq!(resumable(10.0, 3600.0), Some(10.0));
        // Fim: 30 s antes do fim ainda vale; a menos disso, não.
        assert_eq!(resumable(3570.0, 3600.0), Some(3570.0));
        assert_eq!(resumable(3570.1, 3600.0), None);
        assert_eq!(resumable(3600.0, 3600.0), None);
        // Duração desconhecida ou inválida, e posição salva inválida, não convidam.
        assert_eq!(resumable(120.0, 0.0), None);
        assert_eq!(resumable(120.0, f64::NAN), None);
        assert_eq!(resumable(120.0, f64::INFINITY), None);
        assert_eq!(resumable(f64::NAN, 3600.0), None);
        // Faixa curta: as duas bordas só coexistem na janela exata de 10 s.
        assert_eq!(resumable(10.0, 40.0), Some(10.0));
        assert_eq!(resumable(11.0, 40.0), None);
    }

    /// The first seconds of a file say nothing of where the person was in it; its end does.
    #[test]
    fn the_first_seconds_do_not_replace_a_saved_place() {
        assert_eq!(place_to_remember(2.0, 3600.0, Some(1200.0)), None);
        assert_eq!(place_to_remember(9.9, 0.0, Some(1200.0)), None);
        assert_eq!(place_to_remember(10.0, 3600.0, Some(1200.0)), Some(10.0));
        assert_eq!(place_to_remember(2.0, 3600.0, None), Some(2.0));
        assert_eq!(place_to_remember(2.0, 3600.0, Some(4.0)), Some(2.0));
        assert_eq!(place_to_remember(3598.0, 3600.0, Some(1200.0)), Some(0.0));
        assert_eq!(place_to_remember(4.0, 5.0, Some(1200.0)), Some(0.0), "a short file that ended");
    }

    /// Play sem o botão "Retomar" começa SEMPRE do zero; só o pedido explícito
    /// (e válido) abre na posição salva.
    #[test]
    fn play_sem_retomar_comeca_do_zero() {
        assert_eq!(open_position(false, Some(1200.0), 3600.0), 0.0);
        assert_eq!(open_position(false, None, 3600.0), 0.0);
        assert_eq!(open_position(true, Some(1200.0), 3600.0), 1200.0);
        // Pedido explícito com posição fora da faixa digna também abre do começo.
        assert_eq!(open_position(true, Some(2.0), 3600.0), 0.0);
        assert_eq!(open_position(true, Some(3590.0), 3600.0), 0.0);
        assert_eq!(open_position(true, None, 3600.0), 0.0);
    }

    /// O tamanho que a janela 1:1 usa é o de EXIBIÇÃO: PAR anamórfico na
    /// largura antes da rotação, rotação de 90° troca os eixos.
    #[test]
    fn tamanho_de_exibicao_do_video() {
        // 1080p quadrado: o container é o que a tela mostra.
        assert_eq!(window_video_px(1920, 1080, (1, 1), 0), (1920, 1080));
        assert_eq!(window_video_px(1920, 1080, (0, 0), 0), (1920, 1080));
        // Girado 90°/270°: a janela fica retrato.
        assert_eq!(window_video_px(1920, 1080, (1, 1), 1), (1080, 1920));
        assert_eq!(window_video_px(1920, 1080, (1, 1), 3), (1080, 1920));
        // 180° não troca eixos.
        assert_eq!(window_video_px(1920, 1080, (1, 1), 2), (1920, 1080));
        // PAR 4:3 em 720×576 (PAL): 960 px de exibição.
        assert_eq!(window_video_px(720, 576, (4, 3), 0), (960, 576));
        // A rotação vem DEPOIS do PAR: girar o 960×576 dá 576×960.
        assert_eq!(window_video_px(720, 576, (4, 3), 1), (576, 960));
        // Dimensão desconhecida não inventa janela.
        assert_eq!(window_video_px(0, 1080, (1, 1), 0), (0, 0));
        assert_eq!(window_video_px(1920, 0, (1, 1), 0), (0, 0));
    }
}
