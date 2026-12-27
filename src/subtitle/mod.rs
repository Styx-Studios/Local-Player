//! Legendas: arquivo externo (SRT, WebVTT, ASS/SSA) e faixa embutida no
//! container (SubRip/WebVTT/ASS do Matroska e `tx3g`/`mov_text` do MP4).
//!
//! O arquivo externo é procurado ao lado do vídeo com o mesmo nome-base e qualquer
//! sufixo de idioma (`filme.srt`, `filme.por.srt`, `filme.pt-BR.forced.ass`, ...) - a
//! ordem de preferência fica em [`pick_sidecar`]; o usuário também carrega um à mão
//! (arrastando para a janela ou pela paleta). O parser de cada formato é
//! tolerante: BOM UTF-8/UTF-16, CRLF/CR solto, marcação desconhecida e entradas
//! quebradas (puladas, nunca abortam o arquivo).
//!
//! A legenda **embutida** vem do fork do FilmCraft ([`embedded`]): o container
//! entrega as amostras com início/fim em segundos e o payload cru; o app
//! interpreta por formato (SRT/VTT sintéticos, script ASS reconstruído do
//! `CodecPrivate`, ou [`tx3g`]). Externa vence embutida quando as duas existem.
//!
//! A seleção é pelo relógio do motor: quem chama passa o tempo de mídia e
//! recebe a cue ativa ([`Subtitles::cue_at`]). Posição/tamanho da legenda sobre
//! o vídeo são matemática pura ([`layout::place`]), testável sem GPU; o estilo
//! (fonte, cores, alinhamento, margens) já sai resolvido dos parsers.
//!
//! Limitações do ASS (posicionamento absoluto, karaokê, desenho, `\t`...) estão
//! documentadas em [`ass`]; as do `tx3g` (estilo por trecho, caixa, karaokê) em
//! [`tx3g`].

mod ass;
mod embedded;
mod layout;
mod srt;
mod tx3g;

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

use crate::engine::Wanted;

pub use embedded::{Embedded, Source, choose_source, language_matches, preferred_language};
pub use filmcraft_codecs::subtitles::SubtitleSample as EmbeddedSample;
pub use layout::{Margins, place};

/// Alinhamento horizontal da cue dentro da área do vídeo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HAlign {
    Left,
    Center,
    Right,
}

/// Alinhamento vertical da cue dentro da área do vídeo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VAlign {
    Top,
    Middle,
    Bottom,
}

/// Onde a cue é ancorada. `x`/`y` só existem quando o arquivo pede uma posição
/// explícita (`position:`/`line:` em % no WebVTT); frações de 0 a 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Anchor {
    pub h: HAlign,
    pub v: VAlign,
    pub x: Option<f32>,
    pub y: Option<f32>,
}

impl Default for Anchor {
    fn default() -> Self {
        Self { h: HAlign::Center, v: VAlign::Bottom, x: None, y: None }
    }
}

/// Família de fonte: a egui só tem estas duas (o ASS pede pelo nome e a gente
/// classifica por ele).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    Proportional,
    Monospace,
}

/// Como o texto se destaca do vídeo: caixa semitransparente (SRT/VTT) ou
/// contorno (ASS com `BorderStyle` 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backdrop {
    Box,
    Outline,
}

/// Estilo efetivo de uma cue (no ASS, já resolvido contra o `Style` do script).
#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    /// Tamanho da fonte como fração da altura da imagem.
    pub size: f32,
    pub family: Family,
    pub bold: bool,
    pub italic: bool,
    /// Cor do texto (RGB).
    pub color: [u8; 3],
    /// Cor do contorno (ASS `OutlineColour`/`BackColour`).
    pub outline: [u8; 3],
    pub backdrop: Backdrop,
    /// Margens como fração da largura (l/r) e da altura (v) da imagem.
    pub margin_l: f32,
    pub margin_r: f32,
    pub margin_v: f32,
}

impl Default for Style {
    /// Aquilo que um SRT/VTT sem estilo declara: texto claro, contorno escuro,
    /// caixa semitransparente e margens proporcionais à imagem.
    fn default() -> Self {
        Self {
            size: 0.05,
            family: Family::Proportional,
            bold: false,
            italic: false,
            color: [255, 255, 255],
            outline: [0, 0, 0],
            backdrop: Backdrop::Box,
            margin_l: 0.02,
            margin_r: 0.02,
            margin_v: 0.035,
        }
    }
}

/// Um trecho de texto com estilo próprio (o ASS muda negrito/itálico/cor no
/// meio da linha; SRT e VTT produzem um segmento só).
#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    /// Cor só deste trecho (`\c&H...&`); `None` = a cor do estilo.
    pub color: Option<[u8; 3]>,
}

/// Uma entrada de legenda — tempos em segundos de mídia (`start < end`).
#[derive(Clone, Debug, PartialEq)]
pub struct Cue {
    pub start: f64,
    pub end: f64,
    pub segments: Vec<Segment>,
    pub style: Style,
    pub anchor: Anchor,
}

/// Legenda carregada de um arquivo externo.
pub struct Subtitles {
    /// Ordenadas por `start` (a busca para na primeira cue futura).
    cues: Vec<Cue>,
    /// Arquivo de origem (nome mostrado no hover do botão de legenda).
    pub path: String,
}

impl Subtitles {
    /// Lê e interpreta um `.srt`/`.vtt`/`.ass`/`.ssa`. Entradas malformadas são
    /// puladas; erro só quando o arquivo não lê ou não sobra nenhuma entrada
    /// válida.
    pub fn load(path: &Path) -> Result<Self, String> {
        let bytes = read(path, LARGEST).map_err(|e| format!("{}: {e}", path.display()))?;
        let text = decode(&bytes);
        let parsed = match format_of(path, &text) {
            Format::Ass => ass::parse(&text),
            Format::Vtt => srt::parse(&text, true),
            Format::Srt => srt::parse(&text, false),
        };
        for warning in &parsed.warnings {
            say!("engine: legenda: {}: {warning}", path.display());
        }
        if parsed.cues.is_empty() {
            return Err(format!("{}: nenhuma legenda válida", path.display()));
        }
        Ok(Self { cues: parsed.cues, path: path.display().to_string() })
    }

    /// Cue ativa em `time` (segundos de mídia). Cues que se sobrepõem: vence a
    /// que começou por último.
    pub fn cue_at(&self, time: f64) -> Option<&Cue> {
        if !time.is_finite() {
            return None;
        }
        let mut active = None;
        for cue in &self.cues {
            if cue.start > time {
                break;
            }
            if time < cue.end {
                active = Some(cue);
            }
        }
        active
    }
}

/// A subtitle file larger than this is not one: the longest ASS, with its effects, has a few megabytes.
const LARGEST: u64 = 32 * 1024 * 1024;

/// The file at `path`, unless it is larger than `largest`.
fn read(path: &Path, largest: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.take(largest + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > largest { Err(std::io::Error::other("too large to be a subtitle file")) } else { Ok(bytes) }
}

/// What [`look_for`] found.
pub enum Found {
    /// The file next to the video. Nothing comes after it.
    External(Subtitles),
    /// The file next to the video can't be read (its name): the tracks of the container come next.
    Refused(String),
    /// The container's tracks, which may be none.
    Embedded(Vec<Embedded>),
}

/// Looks for the subtitles of `media`: the file next to it and, without one that can be read, the tracks of the container.
/// It reads a folder and files that may be slow, so it goes in a thread of its own, and tells as it finds.
pub fn look_for(media: &Path, preferred: &str, wanted: Wanted, tell: &Sender<Found>) {
    // The video may have closed since: then nobody is there to be told.
    if let Some(file) = find_for(media, preferred) {
        match Subtitles::load(&file) {
            Ok(subs) => {
                say!("engine: legenda: externa {}", file.display());
                let _ = tell.send(Found::External(subs));
                return;
            }
            Err(e) => {
                say!("engine: legenda: {e}");
                let _ = tell.send(Found::Refused(file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
            }
        }
    }
    if !wanted.still() {
        return;
    }
    match embedded::load(media, wanted) {
        Ok(tracks) => {
            let _ = tell.send(Found::Embedded(tracks));
        }
        Err(e) => say!("engine: legenda embutida: {e}"),
    }
}

/// Formato efetivo do arquivo: a extensão manda; sem extensão conhecida, um
/// sniff no conteúdo (VTT tem cabeçalho, ASS tem seções).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Srt,
    Vtt,
    Ass,
}

fn format_of(path: &Path, text: &str) -> Format {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "ass" | "ssa" => Format::Ass,
        "vtt" => Format::Vtt,
        "srt" | "sub" => Format::Srt,
        _ => {
            let head = text.trim_start_matches('\u{feff}').trim_start();
            if head.starts_with("WEBVTT") {
                Format::Vtt
            } else if text.contains("[Script Info]") || text.contains("[Events]") || text.lines().any(|l| l.trim_start().starts_with("Dialogue:")) {
                Format::Ass
            } else {
                Format::Srt
            }
        }
    }
}

/// Subtitle file extensions the player reads, in order of preference for the same name.
pub const EXTENSIONS: &[&str] = &["srt", "vtt", "ass", "ssa"];

/// Is `path` a subtitle file the player reads (by extension)?
pub fn is_subtitle(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// The subtitle file next to `media` to load, or `None`. `preferred` is the language to favour (ISO 639-2
/// or a short code, from the app's language).
pub fn find_for(media: &Path, preferred: &str) -> Option<PathBuf> {
    let dir = media.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let names: Vec<String> =
        std::fs::read_dir(dir).ok()?.flatten().filter(|e| e.path().is_file()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    pick_sidecar(media, &names, preferred).map(|name| dir.join(name))
}

/// Among the file names of the video's folder, the subtitle that belongs to `media`: same base name
/// (case ignored), then an optional tag of dot-separated parts (`.pt-BR`, `.por`, `.en.forced`), then a
/// subtitle extension. Preference: no tag (`movie.srt`, the one the user put there for this video),
/// then a tag in the preferred language, then any other tag; a `forced` tag (signs only) after the
/// full ones; then SRT before VTT before ASS/SSA; then by name.
fn pick_sidecar(media: &Path, names: &[String], preferred: &str) -> Option<String> {
    let stem = media.file_stem()?.to_string_lossy().to_lowercase();
    if stem.is_empty() {
        return None;
    }
    let mut best: Option<((u8, bool, usize), &String)> = None;
    for name in names {
        let lower = name.to_lowercase();
        let Some((rest, ext)) = lower.rsplit_once('.') else { continue };
        let Some(ext_rank) = EXTENSIONS.iter().position(|e| *e == ext) else { continue };
        let tag = if rest == stem {
            ""
        } else if let Some(tag) = rest.strip_prefix(&stem).and_then(|t| t.strip_prefix('.')) {
            tag
        } else {
            continue;
        };
        let parts: Vec<&str> = tag.split('.').filter(|p| !p.is_empty()).collect();
        let forced = parts.iter().any(|p| matches!(*p, "forced" | "signs"));
        let rank = if parts.is_empty() {
            0
        } else if parts.iter().any(|p| embedded::language_matches(preferred, p)) {
            1
        } else {
            2
        };
        let key = (rank, forced, ext_rank);
        if best.as_ref().is_none_or(|(k, n)| key < *k || (key == *k && name < *n)) {
            best = Some((key, name));
        }
    }
    best.map(|(_, name)| name.clone())
}

/// Bytes do arquivo → texto: BOM UTF-8/UTF-16 (LE/BE); UTF-8 normal; sem
/// UTF-8 válido assume Latin-1 (legenda antiga gravada em cp1252/latin-1).
fn decode(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(b"\xEF\xBB\xBF") {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if let Some(rest) = bytes.strip_prefix(b"\xFF\xFE") {
        return decode_utf16(rest, true);
    }
    if let Some(rest) = bytes.strip_prefix(b"\xFE\xFF") {
        return decode_utf16(rest, false);
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_owned(),
        Err(_) => bytes.iter().copied().map(char::from).collect(),
    }
}

fn decode_utf16(bytes: &[u8], little_endian: bool) -> String {
    let units: Vec<u16> =
        bytes.as_chunks::<2>().0.iter().map(|pair| if little_endian { u16::from_le_bytes(*pair) } else { u16::from_be_bytes(*pair) }).collect();
    String::from_utf16_lossy(&units)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cues_of(src: &str, vtt: bool) -> Vec<Cue> {
        srt::parse(src, vtt).cues
    }

    #[test]
    fn utf16_le_com_bom_decodifica() {
        let mut bytes = vec![0xFF, 0xFE];
        for unit in "1\n00:00:01,000 --> 00:00:02,000\nção\n".encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let cues = cues_of(&decode(&bytes), false);
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].segments[0].text, "ção");
    }

    /// Sem UTF-8 válido, o fallback Latin-1 mantém os acentos de SRT antigo.
    #[test]
    fn latim1_de_fallback() {
        assert_eq!(decode(&[0x4F, 0x6C, 0xE1]), "Olá");
    }

    #[test]
    fn texto_ativo_pelo_relogio() {
        let cues = cues_of("1\n00:00:01,000 --> 00:00:02,000\nA\n\n2\n00:00:02,000 --> 00:00:03,000\nB\n", false);
        let subs = Subtitles { cues, path: String::new() };
        assert_eq!(subs.cue_at(0.5), None);
        assert_eq!(subs.cue_at(1.0).map(|c| c.segments[0].text.as_str()), Some("A"));
        assert_eq!(subs.cue_at(1.999).map(|c| c.segments[0].text.as_str()), Some("A"));
        assert_eq!(subs.cue_at(2.0).map(|c| c.segments[0].text.as_str()), Some("B"), "fim exclusivo/começo do próximo");
        assert_eq!(subs.cue_at(3.0), None);
        assert_eq!(subs.cue_at(f64::NAN), None);
        assert_eq!(subs.cue_at(f64::INFINITY), None);
    }

    /// Cue sobreposta: vence a que começou por último.
    #[test]
    fn cue_sobreposta_mais_recente_vence() {
        let cues = cues_of("1\n00:00:01,000 --> 00:00:05,000\nlonga\n\n2\n00:00:02,000 --> 00:00:03,000\ncurta\n", false);
        let subs = Subtitles { cues, path: String::new() };
        assert_eq!(subs.cue_at(2.5).map(|c| c.segments[0].text.as_str()), Some("curta"));
        assert_eq!(subs.cue_at(4.0).map(|c| c.segments[0].text.as_str()), Some("longa"));
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn legenda_ao_lado_sem_sufixo_vence() {
        let media = Path::new("videos/Filme.mkv");
        let found = pick_sidecar(media, &names(&["Filme.mkv", "Filme.en.srt", "Filme.ass", "filme.srt", "Outro.srt"]), "por");
        assert_eq!(found.as_deref(), Some("filme.srt"), "same name, case ignored, SRT before ASS");
        assert_eq!(pick_sidecar(media, &names(&["Filme.ass", "Filme.vtt"]), "por").as_deref(), Some("Filme.vtt"));
    }

    /// Language suffixes of every common shape are found (the old list only knew `.pt-br`, `.pt`, `.en`,
    /// `.es`, so `movie.por.srt` was never loaded), and the app's language wins among them.
    #[test]
    fn sufixo_de_idioma_qualquer_e_o_idioma_do_app_vence() {
        let media = Path::new("Série S01E01.mkv");
        let all = names(&["Série S01E01.eng.srt", "Série S01E01.por.srt", "Série S01E01.pt-BR.forced.srt", "Série S01E01.spa.ass"]);
        assert_eq!(pick_sidecar(media, &all, "por").as_deref(), Some("Série S01E01.por.srt"));
        assert_eq!(pick_sidecar(media, &all, "eng").as_deref(), Some("Série S01E01.eng.srt"));
        assert_eq!(pick_sidecar(media, &all, "spa").as_deref(), Some("Série S01E01.spa.ass"));
        assert_eq!(
            pick_sidecar(media, &names(&["Série S01E01.pt-BR.forced.srt", "Série S01E01.pt-BR.srt"]), "por").as_deref(),
            Some("Série S01E01.pt-BR.srt"),
            "full before forced"
        );
        assert_eq!(
            pick_sidecar(media, &names(&["Série S01E01.jpn.srt"]), "por").as_deref(),
            Some("Série S01E01.jpn.srt"),
            "another language still beats none"
        );
    }

    #[test]
    fn nome_parecido_nao_conta() {
        let media = Path::new("Filme.mkv");
        assert_eq!(pick_sidecar(media, &names(&["Filme 2.srt", "Filmes.srt", "Filme.txt", "Filme.idx", "Filme.sub"]), "por"), None);
        assert_eq!(pick_sidecar(Path::new(""), &names(&["a.srt"]), "por"), None);
        assert!(is_subtitle(Path::new("x.ASS")) && !is_subtitle(Path::new("x.mkv")));
    }

    #[test]
    fn find_for_le_a_pasta_do_video() {
        let dir = crate::scratch::folder("sidecar");
        std::fs::write(dir.join("ep.mkv"), b"").expect("video");
        std::fs::write(dir.join("ep.por.srt"), b"").expect("sub");
        assert_eq!(find_for(&dir.join("ep.mkv"), "por"), Some(dir.join("ep.por.srt")));
        assert_eq!(find_for(&dir.join("other.mkv"), "por"), None);
    }

    /// A extensão vence; sem extensão conhecida o conteúdo decide.
    #[test]
    fn formato_pelo_nome_ou_pelo_conteudo() {
        assert_eq!(format_of(Path::new("a.ass"), "irrelevante"), Format::Ass);
        assert_eq!(format_of(Path::new("a.SSA"), ""), Format::Ass);
        assert_eq!(format_of(Path::new("a.vtt"), ""), Format::Vtt);
        assert_eq!(format_of(Path::new("a.srt"), "[Script Info]"), Format::Srt);
        assert_eq!(format_of(Path::new("a.txt"), "WEBVTT\n\n00:00.000 --> 00:01.000\nx\n"), Format::Vtt);
        assert_eq!(format_of(Path::new("a.txt"), "[Script Info]\n[Events]\n"), Format::Ass);
        assert_eq!(format_of(Path::new("a.txt"), "1\n00:00:01,000 --> 00:00:02,000\nx\n"), Format::Srt);
    }

    /// A film renamed `.srt` is not read into the memory.
    #[test]
    fn a_file_too_large_to_be_a_subtitle_is_refused() {
        let path = crate::scratch::folder("subs-size").join("film.srt");
        std::fs::write(&path, [b'x'; 100]).unwrap();
        assert_eq!(read(&path, 100).unwrap().len(), 100);
        assert!(read(&path, 99).is_err());
    }

    /// The file next to the video wins; one that can't be read is told, and the search goes on in the container.
    #[test]
    fn what_is_looked_for_and_in_which_order() {
        let folder = crate::scratch::folder("subs-order");
        let film = folder.join("film.mkv");
        std::fs::write(&film, "not a container").unwrap();
        let found = || {
            let (tell, told) = std::sync::mpsc::channel();
            look_for(&film, "eng", Wanted::default(), &tell);
            drop(tell);
            told.iter()
                .map(|found| match found {
                    Found::External(subs) => subs.path,
                    Found::Refused(name) => format!("refused {name}"),
                    Found::Embedded(tracks) => format!("{} tracks", tracks.len()),
                })
                .collect::<Vec<_>>()
        };
        assert!(found().is_empty(), "no file, and a container that can't be read");
        let file = folder.join("film.srt");
        std::fs::write(&file, "nothing").unwrap();
        assert_eq!(found(), ["refused film.srt"]);
        std::fs::write(&file, "1\n00:00:01,000 --> 00:00:02,000\nhello\n").unwrap();
        assert_eq!(found(), [file.display().to_string()]);
    }

    /// `Subtitles::load` de ponta a ponta: escolhe o parser pela extensão, avisa
    /// o que ignorou e erra só quando não sobra cue.
    #[test]
    fn load_escolhe_o_parser_e_avisa() {
        let dir = crate::scratch::folder("subs");
        let ass = dir.join("filme.ass");
        std::fs::write(
            &ass,
            concat!(
                "[Script Info]\nPlayResX: 1920\nPlayResY: 1080\n",
                "[Events]\n",
                "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
                "Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\\an8}olá\n",
            ),
        )
        .expect("write ass");
        let subs = Subtitles::load(&ass).expect("ass válido");
        assert_eq!(subs.cue_at(1.5).map(|c| c.segments[0].text.as_str()), Some("olá"));
        assert!((subs.cue_at(1.5).map(|c| c.style.size).unwrap_or(0.0) - 20.0 / 1080.0).abs() < 1e-6);

        let vtt = dir.join("filme.vtt");
        std::fs::write(&vtt, "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\nvtt ok\n").expect("write vtt");
        assert_eq!(Subtitles::load(&vtt).expect("vtt válido").cue_at(1.5).map(|c| c.segments[0].text.as_str()), Some("vtt ok"));

        let empty = dir.join("vazio.srt");
        std::fs::write(&empty, "sem nada aqui\n").expect("write vazio");
        assert!(Subtitles::load(&empty).is_err());
    }
}
