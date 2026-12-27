//! CLI de diagnóstico do player (parse manual: nenhuma dependência nova).
//!
//! - `local-player-rs [--] <arquivo...>` — comportamento normal (janela);
//! - `local-player-rs --probe <arquivo>` — metadados do container e sai;
//! - `local-player-rs --bench <arquivo> [--seconds N]` — decode puro, sem
//!   janela/áudio/GPU, e sai com o relatório.
//!
//! No Windows o release é subsistema GUI (sem console): quando não há stdout
//! herdado, o CLI se anexa ao console do PowerShell e escreve em `CONOUT$`
//! (com a code page em UTF-8), senão a saída se perderia.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

use craft_mcp::control_auth::option_name;

use crate::automation::launch::is_option;
use crate::engine;

/// O que a linha de comando pediu.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// Abre a janela com estes arquivos (viram mídia da playlist, como sempre).
    Run(Vec<OsString>),
    Help,
    Version,
    Probe(String),
    Bench {
        path: String,
        seconds: Option<f64>,
        hw: HwPolicy,
    },
}

/// Media Foundation (ou o backend da plataforma) na frente dos decoders SW, ou
/// só os pure-Rust — o `--bench` roda os dois para comparar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HwPolicy {
    Auto,
    Off,
}

impl HwPolicy {
    fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "auto" | "on" => Ok(Self::Auto),
            "off" => Ok(Self::Off),
            _ => Err("--hw precisa de auto ou off".into()),
        }
    }
}

/// `--help` or `--version`, anywhere before `--`: they win over what is wrong elsewhere on the line.
fn info(args: &[OsString]) -> Option<Command> {
    let asks = |names: [&str; 2]| args.iter().take_while(|arg| *arg != "--").any(|arg| names.iter().any(|name| arg == name));
    if asks(["-h", "--help"]) {
        Some(Command::Help)
    } else if asks(["-V", "--version"]) {
        Some(Command::Version)
    } else {
        None
    }
}

/// The value after an option. What begins with `-` is not one, but the next option: a file with such a name goes after
/// `--`, which ends the options and leaves it here in `after`.
fn value<'a>(it: &mut std::slice::Iter<'a, OsString>, after: &mut std::slice::Iter<'a, OsString>, needs: &str) -> Result<&'a str, String> {
    let next = match it.as_slice().first() {
        Some(next) if is_option(&next.to_string_lossy()) => None,
        Some(_) => it.next(),
        None => after.next(),
    };
    let next = next.ok_or(needs)?;
    next.to_str().ok_or_else(|| format!("{needs}, em texto válido"))
}

/// Interpreta os args (sem o nome do programa): `args` são os de antes do `--`, `files` os de depois, que são sempre
/// arquivos. `Err` = uso incorreto.
///
/// No error repeats a value: one in the wrong place may be the control token. An option it does not know is told by
/// its name.
pub fn parse(args: &[OsString], files: &[OsString]) -> Result<Command, String> {
    parse_with(args, files, Path::is_file)
}

fn parse_with(args: &[OsString], files: &[OsString], is_file: impl Fn(&Path) -> bool) -> Result<Command, String> {
    if let Some(info) = info(args) {
        return Ok(info);
    }
    let mut probe: Option<String> = None;
    let mut bench: Option<(String, Option<f64>, HwPolicy)> = None;
    let mut media: Vec<OsString> = Vec::new();
    let (mut it, mut after) = (args.iter(), files.iter());
    while let Some(arg) = it.next() {
        // A name that is not text is a file's: `launch::parse` refused the options among them.
        let Some(text) = arg.to_str() else {
            media.push(arg.clone());
            continue;
        };
        match text {
            "--probe" => probe = Some(value(&mut it, &mut after, "--probe precisa de um arquivo")?.to_owned()),
            "--bench" => bench = Some((value(&mut it, &mut after, "--bench precisa de um arquivo")?.to_owned(), None, HwPolicy::Auto)),
            "--seconds" => {
                let needs = "--seconds precisa de um número maior que 0";
                let secs = value(&mut it, &mut [].iter(), needs)?.parse().ok().filter(|secs: &f64| secs.is_finite() && *secs > 0.0);
                let secs = secs.ok_or(needs)?;
                match bench.as_mut() {
                    Some((_, slot, _)) => *slot = Some(secs),
                    None => return Err("--seconds só vale com --bench".into()),
                }
            }
            "--hw" => {
                let policy = HwPolicy::parse(value(&mut it, &mut [].iter(), "--hw precisa de auto ou off")?)?;
                match bench.as_mut() {
                    Some((_, _, slot)) => *slot = policy,
                    None => return Err("--hw só vale com --bench".into()),
                }
            }
            // `-name.mkv`, dragged from the current folder: with one dash it may be a file. With two it is an option.
            other if is_option(other) && (other.starts_with("--") || !is_file(Path::new(other))) => {
                return Err(format!("opção desconhecida: {}", option_name(other)));
            }
            _ => media.push(arg.clone()),
        }
    }
    media.extend(after.cloned());
    match (probe, bench) {
        (Some(_), Some(_)) => Err("use --probe ou --bench, não os dois".into()),
        (Some(path), None) => Ok(Command::Probe(path)),
        (None, Some((path, seconds, hw))) => Ok(Command::Bench { path, seconds, hw }),
        (None, None) => Ok(Command::Run(media)),
    }
}

/// The help and the version, for the whole line before anything else of it is looked at. `Some(code)` = the process
/// leaves with it.
pub fn run_info(args: &[OsString]) -> Option<u8> {
    let mut out = output();
    match info(args)? {
        Command::Version => {
            let _ = writeln!(out, "local-player-rs {}", env!("CARGO_PKG_VERSION"));
        }
        _ => print_help(&mut out),
    }
    Some(0)
}

/// Executa o que o CLI pediu. `Ok(arquivos)` = sem comando de diagnóstico (segue para
/// a janela, com eles). `Err(código)` = o processo deve sair com esse código.
pub fn run(args: &[OsString], files: &[OsString]) -> Result<Vec<OsString>, u8> {
    let command = match parse(args, files) {
        Ok(c) => c,
        Err(e) => {
            let mut out = output();
            let _ = writeln!(out, "local-player-rs: {e}\n");
            print_help(&mut out);
            return Err(2);
        }
    };
    Err(match command {
        Command::Run(files) => return Ok(files),
        Command::Help | Command::Version => run_info(args).unwrap_or(0),
        Command::Probe(path) => {
            let mut out = output();
            match engine::probe(&path) {
                Ok(report) => {
                    let _ = print_probe(&mut out, &report);
                    0
                }
                Err(e) => {
                    let _ = writeln!(out, "probe: {e}");
                    1
                }
            }
        }
        Command::Bench { path, seconds, hw } => {
            let mut out = output();
            // Política do hwdec: `auto` deixa o decoder do SO na frente dos SW;
            // `off` mede o baseline pure-Rust no mesmo binário.
            filmcraft_codecs::hw::set_hardware_decoding(hw != HwPolicy::Off);
            // Each on its own: a film whose picture is refused may have a sound that isn't.
            let (film, sounds) = (engine::bench(&path, seconds), engine::bench_sound(&path, seconds));
            if let Ok(Some(report)) = &film {
                let _ = print_bench(&mut out, report);
            }
            if let Ok(sounds) = &sounds {
                let _ = print_sounds(&mut out, sounds);
            }
            match film.err().or(sounds.err()) {
                Some(e) => {
                    let _ = writeln!(out, "bench: {e}");
                    1
                }
                None => 0,
            }
        }
    })
}

fn print_help(out: &mut dyn Write) {
    let _ = writeln!(
        out,
        "local-player-rs {} — player local de mídia (Rust puro)\n\
         \n\
         USO:\n\
         \x20 local-player-rs [--] [arquivo...]             abre a janela; depois de -- tudo é arquivo\n\
         \x20 local-player-rs --probe <arquivo>              metadados do container e sai\n\
         \x20 local-player-rs --bench <arquivo> [--seconds N] [--hw auto|off]\n\
         \x20                                                decode puro de vídeo e som (sem UI/alto-falante/GPU)\n\
         \x20 local-player-rs --version | --help\n\
         \x20 local-player-rs mcp | run | commands --help    automação (em inglês)\n\
         \n\
         Uma opção que o player não conhece é um erro (código de saída 2), e nenhuma janela abre.\n\
         \n\
         DIAGNÓSTICO EM TEMPO REAL:\n\
         \x20 tecla D               overlay de estatísticas no vídeo\n\
         \x20 LOCALPLAYER_STATS=<arquivo.csv|1>   uma linha por segundo\n\
         \x20 LOCALPLAYER_FRAME_CACHE_MB=<MB>     teto do cache de frames (padrão 128)\n\
         \x20 LOCALPLAYER_DECODE_THREADS=<N>      threads de decode / pool (padrão 0 = todos)\n\
         \x20 LOCALPLAYER_HDR_PEAK=<nits>         pico do tonemap PQ (padrão 1000)\n\
         \x20 LOCALPLAYER_HDR_TONEMAP=<operador>  bt2390 (padrão) ou hable",
        env!("CARGO_PKG_VERSION")
    );
}

/// Formata segundos como `h:mm:ss.mmm`.
fn fmt_duration(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "desconhecida".into();
    }
    let total_ms = (secs * 1000.0).round() as u64;
    let (h, m, s, ms) = (total_ms / 3_600_000, (total_ms / 60_000) % 60, (total_ms / 1000) % 60, total_ms % 1000);
    if h > 0 { format!("{h}:{m:02}:{s:02}.{ms:03}") } else { format!("{m}:{s:02}.{ms:03}") }
}

/// bit/s → "Mb/s" legível.
fn fmt_bitrate(bps: u64) -> String {
    let mbps = bps as f64 / 1e6;
    format!("{mbps:.2} Mb/s")
}

fn print_probe(out: &mut dyn Write, r: &engine::ProbeReport) -> std::io::Result<()> {
    writeln!(out, "file       {}", r.path)?;
    writeln!(out, "container  {}", r.container)?;
    writeln!(out, "duration   {} ({:.3} s)", fmt_duration(r.duration), r.duration)?;
    if let Some(size) = r.file_size {
        writeln!(out, "size       {:.2} MB", size as f64 / (1024.0 * 1024.0))?;
    }
    if let Some(bps) = r.bitrate {
        writeln!(out, "bitrate    {}", fmt_bitrate(bps))?;
    }
    match &r.video {
        Some(v) => {
            writeln!(out, "video      {} {}x{} {:.3} fps {}", v.codec, v.width, v.height, v.fps, v.pixel_format)?;
            if v.has_alpha {
                writeln!(out, "           alpha: yes")?;
            }
            if let Some(bps) = v.bitrate {
                writeln!(out, "           stream bitrate {}", fmt_bitrate(bps))?;
            }
        }
        None => writeln!(out, "video      (nenhum)")?,
    }
    writeln!(out, "hwdec      {}", r.hwdec)?;
    if r.audio.is_empty() {
        writeln!(out, "audio      (nenhum)")?;
    }
    for (i, a) in r.audio.iter().enumerate() {
        let bits = a.bits_per_sample.map_or(String::new(), |b| format!(" {b} bits"));
        let mut label: Vec<String> = Vec::new();
        if !a.track.language.is_empty() {
            label.push(a.track.language.clone());
        }
        if !a.track.title.is_empty() {
            label.push(format!("\"{}\"", a.track.title));
        }
        if a.track.default {
            label.push("default".into());
        }
        if a.track.forced {
            label.push("forced".into());
        }
        let label = if label.is_empty() { String::new() } else { format!("  {}", label.join(" ")) };
        writeln!(out, "audio #{}   {} {} Hz {} ch{}{label}", i + 1, a.codec, a.sample_rate, a.channels, bits)?;
    }
    if r.subtitles.is_empty() {
        writeln!(out, "subtitles  (nenhuma)")?;
    }
    for (i, s) in r.subtitles.iter().enumerate() {
        let support = if s.supported { "" } else { "  (não suportada pelo player)" };
        let name = if s.name.is_empty() { String::new() } else { format!("  \"{}\"", s.name) };
        writeln!(out, "subtitles #{} {} {}{support}{name}", i + 1, s.language, s.codec)?;
    }
    Ok(())
}

fn print_bench(out: &mut dyn Write, r: &engine::BenchReport) -> std::io::Result<()> {
    writeln!(out, "file       {}", r.path)?;
    writeln!(out, "stream     {} {}x{} {:.3} fps", r.codec, r.width, r.height, r.fps)?;
    writeln!(out, "hwdec      {}", r.hwdec)?;
    writeln!(out, "decoder    {}", r.decoder)?;
    writeln!(out, "decoded    {} frames ({:.2} s de mídia) em {:.3} s de parede", r.frames, r.media_secs, r.wall_secs)?;
    writeln!(out, "decode     {:.1} fps  mean {:.2} ms  p95 {:.2} ms  max {:.2} ms", r.decode_fps, r.mean_ms, r.p95_ms, r.max_ms)?;
    if !r.buckets.is_empty() {
        writeln!(out, "por trecho de 10 s:")?;
        for b in &r.buckets {
            writeln!(out, "  {:>6.0}s  {:>6} frames  {:>7.1} fps", b.media_start, b.frames, b.fps)?;
        }
    }
    writeln!(out, "cache      hits {}  misses {}  seeks {}  evicted {}", r.cache_hits, r.cache_misses, r.seeks, r.evicted)?;
    writeln!(out, "decoder    {:.3} ms/sample   cache {:.1} MB", r.decoder_ms_per_sample, r.cache_mb)?;
    writeln!(out, "rss        {:.1} MB (pico {:.1} MB)", r.rss_mb, r.rss_peak_mb)?;
    Ok(())
}

fn print_sounds(out: &mut dyn Write, sounds: &[engine::BenchSound]) -> std::io::Result<()> {
    for s in sounds {
        let why = s.error.as_ref().map(|why| format!("  ({why})")).unwrap_or_default();
        writeln!(out, "sound      {} {} ch  {:.2} s  peak {:.2}{why}", s.codec, s.channels, s.secs, s.peak)?;
    }
    Ok(())
}

/// Saída do CLI: stdout herdado quando existe; senão o console do processo pai
/// (Windows GUI), com UTF-8.
#[cfg(windows)]
pub(crate) fn output() -> Box<dyn Write> {
    use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE, SetConsoleOutputCP};
    // SAFETY: chamadas de console do próprio processo; handles inválidos viram
    // `Err`/artefato e o fallback é o stdout do Rust.
    let inherited = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }.is_ok();
    if !inherited {
        unsafe {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
            let _ = SetConsoleOutputCP(65001);
        }
    }
    if !inherited && let Ok(file) = std::fs::OpenOptions::new().write(true).open("CONOUT$") {
        return Box::new(file);
    }
    Box::new(std::io::stdout())
}

#[cfg(not(windows))]
pub(crate) fn output() -> Box<dyn Write> {
    Box::new(std::io::stdout())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    fn parse(args: &[OsString]) -> Result<Command, String> {
        super::parse(args, &[])
    }

    #[test]
    fn sem_flags_e_player_normal() {
        assert_eq!(parse(&args(&["filme.mkv", "outro.mp4"])), Ok(Command::Run(args(&["filme.mkv", "outro.mp4"]))));
        assert_eq!(parse(&[]), Ok(Command::Run(vec![])));
    }

    #[test]
    fn probe_consome_o_arquivo() {
        assert_eq!(parse(&args(&["--probe", "a.mkv"])), Ok(Command::Probe("a.mkv".into())));
    }

    #[test]
    fn bench_com_segundos() {
        assert_eq!(
            parse(&args(&["--bench", "a.mkv", "--seconds", "12.5"])),
            Ok(Command::Bench { path: "a.mkv".into(), seconds: Some(12.5), hw: HwPolicy::Auto })
        );
        assert_eq!(parse(&args(&["--bench", "a.mkv"])), Ok(Command::Bench { path: "a.mkv".into(), seconds: None, hw: HwPolicy::Auto }));
    }

    #[test]
    fn bench_pode_forcar_software() {
        assert_eq!(parse(&args(&["--bench", "a.mkv", "--hw", "off"])), Ok(Command::Bench { path: "a.mkv".into(), seconds: None, hw: HwPolicy::Off }));
        assert_eq!(
            parse(&args(&["--bench", "a.mkv", "--hw", "auto"])),
            Ok(Command::Bench { path: "a.mkv".into(), seconds: None, hw: HwPolicy::Auto })
        );
        assert_eq!(HwPolicy::parse("on"), Ok(HwPolicy::Auto));
        assert!(HwPolicy::parse("hardware").is_err());
    }

    #[test]
    fn versao_e_help_vencem() {
        assert_eq!(parse(&args(&["--help"])), Ok(Command::Help));
        assert_eq!(parse(&args(&["-V"])), Ok(Command::Version));
    }

    #[test]
    fn erros_de_uso_sao_claros() {
        assert!(parse(&args(&["--probe"])).is_err());
        assert!(parse(&args(&["--probe", "a.mkv", "--bench", "b.mkv"])).is_err());
        assert!(parse(&args(&["--seconds", "3"])).is_err());
        assert!(parse(&args(&["--bench", "a.mkv", "--seconds", "0"])).is_err());
        assert!(parse(&args(&["--bench", "a.mkv", "--seconds", "abc"])).is_err());
        assert!(parse(&args(&["--bench", "a.mkv", "--hw", "nope"])).is_err());
        assert!(parse(&args(&["--hw", "off"])).is_err(), "--hw só vale com --bench");
        assert!(parse(&args(&["--nope"])).is_err());
    }

    /// `--help` and `--version` answer whatever else is on the line, up to `--`.
    #[test]
    fn the_help_answers_a_line_that_is_wrong() {
        assert_eq!(parse(&args(&["--nope", "--help"])), Ok(Command::Help));
        assert_eq!(info(&args(&["--control", "nope", "-V"])), Some(Command::Version));
        assert_eq!(info(&args(&["--", "--help"])), None);
    }

    /// The value of an option, and what comes after an option it does not know, may be the control token.
    #[test]
    fn no_error_repeats_a_value() {
        let token = "a-token-the-user-chose-0123456789";
        let glued = format!("--control-tokn={token}");
        for line in
            [&["--bench", "a.mkv", "--seconds", token][..], &["--bench", "a.mkv", "--hw", token], &[&glued], &["--probe", &glued], &["-x", token]]
        {
            let e = parse(&args(line)).unwrap_err();
            assert!(!e.contains(token), "{line:?}: {e}");
        }
        assert_eq!(parse(&args(&[&glued])), Err("opção desconhecida: --control-tokn".into()));
        assert_eq!(parse(&args(&["-x"])), Err("opção desconhecida: -x".into()));
    }

    #[test]
    fn a_file_that_begins_with_a_dash_goes_after_two() {
        let files = args(&["-a.mkv", "--b.mkv"]);
        assert_eq!(super::parse(&args(&["c.mkv"]), &files), Ok(Command::Run(args(&["c.mkv", "-a.mkv", "--b.mkv"]))));
        assert_eq!(super::parse(&args(&["--probe"]), &files), Ok(Command::Probe("-a.mkv".into())));
        assert_eq!(parse(&args(&["-"])), Ok(Command::Run(args(&["-"]))));
        // With one dash, a file that is there is a file; with two it is an option, whatever is there.
        assert_eq!(parse_with(&args(&["-a.mkv"]), &[], |_| true), Ok(Command::Run(args(&["-a.mkv"]))));
        assert!(parse_with(&args(&["-a.mkv"]), &[], |_| false).is_err());
        assert!(parse_with(&args(&["--b.mkv"]), &[], |_| true).is_err());
    }

    /// A file whose name is not valid text is still the window's; the diagnostics, which print the name, refuse it.
    #[test]
    fn a_name_that_is_not_text_does_not_stop_the_window() {
        let name = crate::automation::launch::not_text("film");
        assert_eq!(parse(std::slice::from_ref(&name)), Ok(Command::Run(vec![name.clone()])));
        let e = parse(&["--probe".into(), name]).unwrap_err();
        assert!(e.contains("texto válido") && !e.contains("film"), "{e}");
    }

    #[test]
    fn duracoes_formatadas() {
        assert_eq!(fmt_duration(65.5), "1:05.500");
        assert_eq!(fmt_duration(3725.0), "1:02:05.000");
        assert_eq!(fmt_duration(-1.0), "desconhecida");
    }
}
