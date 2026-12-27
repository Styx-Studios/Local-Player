//! Legendas embutidas no container: extração (fork `filmcraft-codecs`) e
//! conversão para o mesmo [`Subtitles`] que a legenda externa usa.
//!
//! A leitura do container fica no fork (`libs/filmcraft/crates/codecs/src/subtitles.rs`):
//! ele devolve, por faixa, idioma/codec e as amostras com início/fim em
//! segundos. Aqui só se traduz o payload de cada formato para cues:
//! `S_TEXT/UTF8` e `S_TEXT/WEBVTT` viram um SRT/VTT sintético (os parsers de
//! [`super::srt`] já são tolerantes), `S_TEXT/ASS` vira um script ASS com o
//! `CodecPrivate` como cabeçalho, e `tx3g` tem parser próprio ([`super::tx3g`]).
//!
//! **Externa vence embutida** (é mais explícita): quem chama só extrai daqui
//! quando não achou arquivo ao lado do vídeo. A escolha da faixa embutida é por
//! idioma do app/sistema e, sem correspondência, a primeira.

use std::path::Path;
use std::sync::Arc;

use filmcraft_codecs::subtitles::{SubtitleCodec, SubtitleSample, SubtitleTrack};

use super::srt;
use super::{Subtitles, tx3g};
use crate::engine::{MediaFile, Wanted};

/// Uma faixa embutida já interpretada, pronta para a UI.
pub struct Embedded {
    /// `Arc` porque a faixa ativa e a lista (tecla C) compartilham as mesmas cues.
    pub subs: Arc<Subtitles>,
    /// Idioma ISO 639-2 declarado pelo container (`und` = não declarado).
    pub language: String,
    /// Nome curto do codec (`subrip`, `ass`, `tx3g`, …).
    pub codec: String,
}

/// Lê todas as faixas de legenda embutidas do arquivo. Faixas com codec que o
/// player não interpreta (bitmap etc.) são registradas no stderr e puladas;
/// falha de container é erro (o chamador decide se vira status/aviso).
///
/// Extracting reads the whole container: it stops as soon as the file is no longer `wanted`.
pub(super) fn load(path: &Path, wanted: Wanted) -> Result<Vec<Embedded>, String> {
    let file = MediaFile::open(path, wanted).map_err(|e| format!("{}: {e}", path.display()))?;
    let tracks = filmcraft_codecs::subtitles::extract(&file.reader()).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for embedded in tracks {
        let track = &embedded.track;
        if !track.codec.is_supported() {
            say!("engine: legenda embutida {} ({}): codec {} não suportado", track.language, track.name, track.codec.name());
            continue;
        }
        match from_payloads(track, &embedded.samples) {
            Ok(mut subs) => {
                say!(
                    "engine: legenda embutida {} ({}){}: {} cues",
                    track.language,
                    track.codec.name(),
                    if track.name.is_empty() { String::new() } else { format!(" \"{}\"", track.name) },
                    subs.cues.len()
                );
                subs.path = path.display().to_string();
                out.push(Embedded { subs: Arc::new(subs), language: track.language.clone(), codec: track.codec.name().to_owned() });
            }
            Err(e) => say!("engine: legenda embutida {} ({}): {e}", track.language, track.name),
        }
    }
    Ok(out)
}

/// Converte as amostras de uma faixa para cues (sem tocar em I/O — é o que os
/// testes cobrem amostra a amostra).
pub fn from_payloads(track: &SubtitleTrack, samples: &[SubtitleSample]) -> Result<Subtitles, String> {
    let cues = match &track.codec {
        SubtitleCodec::SubRip => srt_cues(samples),
        SubtitleCodec::WebVtt => vtt_cues(samples),
        SubtitleCodec::Ass { header, .. } => ass_cues(header, samples)?,
        SubtitleCodec::Tx3g => tx3g::cues(samples),
        SubtitleCodec::Other(name) => return Err(format!("codec de legenda não suportado: {name}")),
    };
    if cues.is_empty() {
        return Err("nenhuma cue válida".into());
    }
    Ok(Subtitles { cues, path: String::new() })
}

/// Texto de uma amostra de legenda textual, sem NULs de preenchimento.
fn body(sample: &SubtitleSample) -> String {
    let text = String::from_utf8_lossy(&sample.data);
    text.trim_end_matches('\0').replace('\u{0000}', "")
}

/// Tempo utilizável: finito e com fim depois do início (amostra quebrada não
/// vira cue).
fn valid_range(sample: &SubtitleSample) -> bool {
    sample.start.is_finite() && sample.end.is_finite() && sample.end > sample.start
}

fn srt_cues(samples: &[SubtitleSample]) -> Vec<super::Cue> {
    let mut text = String::new();
    let mut n = 0;
    for sample in samples {
        let body = body(sample);
        let body = body.trim();
        if body.is_empty() || !valid_range(sample) {
            continue;
        }
        n += 1;
        text.push_str(&format!("{n}\n{} --> {}\n{body}\n\n", stamp_srt(sample.start), stamp_srt(sample.end)));
    }
    srt::parse(&text, false).cues
}

fn vtt_cues(samples: &[SubtitleSample]) -> Vec<super::Cue> {
    let mut text = String::from("WEBVTT\n\n");
    for sample in samples {
        let body = body(sample);
        let body = body.trim();
        if body.is_empty() || !valid_range(sample) {
            continue;
        }
        text.push_str(&format!("{} --> {}\n{body}\n\n", stamp_vtt(sample.start), stamp_vtt(sample.end)));
    }
    srt::parse(&text, true).cues
}

/// The `[Events]` format of the rebuilt script: the order the Dialogue lines below are written in,
/// whatever the `CodecPrivate` declared (SSA says `Marked` where ASS says `Layer`).
const EVENT_FORMAT: &str = "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text";

/// ASS script: the `CodecPrivate` up to its `[Events]` (info and styles) + one `Dialogue:` per sample.
fn ass_cues(header: &[u8], samples: &[SubtitleSample]) -> Result<Vec<super::Cue>, String> {
    if samples.iter().all(|s| body(s).trim().is_empty()) {
        return Ok(Vec::new());
    }
    let header = String::from_utf8_lossy(header).trim_start_matches('\u{feff}').replace("\r\n", "\n").replace('\r', "\n");
    // ASCII lowercase keeps byte offsets, so the position is valid in `header`.
    let head = match header.to_ascii_lowercase().find("[events]") {
        Some(at) => &header[..at],
        None => header.as_str(),
    };
    let mut script = String::new();
    if !head.to_ascii_lowercase().contains("[script info]") {
        script.push_str("[Script Info]\nScriptType: v4.00+\nPlayResX: 1280\nPlayResY: 720\n");
    }
    script.push_str(head);
    if !script.ends_with('\n') {
        script.push('\n');
    }
    script.push_str("[Events]\n");
    script.push_str(EVENT_FORMAT);
    script.push('\n');
    for sample in samples {
        let body = body(sample);
        let line = BlockLine::parse(body.trim());
        let text = line.text.trim().replace('\n', "\\N");
        if text.is_empty() || !valid_range(sample) {
            continue;
        }
        script.push_str(&format!(
            "Dialogue: {},{},{},{},{},{},{},{},{},{text}\n",
            line.layer,
            stamp_ass(sample.start),
            stamp_ass(sample.end),
            line.style,
            line.name,
            line.margin_l,
            line.margin_r,
            line.margin_v,
            line.effect,
        ));
    }
    Ok(super::ass::parse(&script).cues)
}

/// One ASS/SSA block of a Matroska track: `ReadOrder,Layer,Style,Name,MarginL,MarginR,MarginV,Effect,Text`
/// (the Dialogue line without its prefix and without the times, which come from the block). Only the Text
/// may hold commas, so the split stops at the ninth field.
#[derive(Debug, PartialEq, Eq)]
struct BlockLine<'a> {
    layer: &'a str,
    style: &'a str,
    name: &'a str,
    margin_l: &'a str,
    margin_r: &'a str,
    margin_v: &'a str,
    effect: &'a str,
    text: &'a str,
}

impl<'a> BlockLine<'a> {
    /// A payload that is not in the block form (no numeric ReadOrder, fewer than nine fields) is taken
    /// as the bare text of a line in the `Default` style, so a non-conforming muxer still shows words.
    fn parse(raw: &'a str) -> Self {
        let fields: Vec<&str> = raw.splitn(9, ',').collect();
        match fields.as_slice() {
            [read_order, layer, style, name, margin_l, margin_r, margin_v, effect, text] if read_order.trim().parse::<u64>().is_ok() => Self {
                // SSA writes `Marked=0` here; the layer is not used for drawing, so anything else is 0.
                layer: Some(layer.trim()).filter(|l| l.parse::<i64>().is_ok()).unwrap_or("0"),
                style: style.trim(),
                name: name.trim(),
                margin_l: margin_l.trim(),
                margin_r: margin_r.trim(),
                margin_v: margin_v.trim(),
                effect: effect.trim(),
                text,
            },
            _ => Self { layer: "0", style: "Default", name: "", margin_l: "0", margin_r: "0", margin_v: "0", effect: "", text: raw },
        }
    }
}

/// `HH:MM:SS,mmm` (SRT).
fn stamp_srt(seconds: f64) -> String {
    let ms = (seconds.max(0.0) * 1000.0).round() as u64;
    format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, (ms / 60_000) % 60, (ms / 1000) % 60, ms % 1000)
}

/// `HH:MM:SS.mmm` (WebVTT).
fn stamp_vtt(seconds: f64) -> String {
    let ms = (seconds.max(0.0) * 1000.0).round() as u64;
    format!("{:02}:{:02}:{:02}.{:03}", ms / 3_600_000, (ms / 60_000) % 60, (ms / 1000) % 60, ms % 1000)
}

/// `H:MM:SS.cc` (ASS; centésimos).
fn stamp_ass(seconds: f64) -> String {
    let cs = (seconds.max(0.0) * 100.0).round() as u64;
    format!("{}:{:02}:{:02}.{:02}", cs / 360_000, (cs / 6_000) % 60, (cs / 100) % 60, cs % 100)
}

/// Faixa a exibir: a primeira com o idioma preferido; sem correspondência, a
/// primeira da lista (a ordem do container).
pub fn pick(tracks: &[Embedded], preferred: &str) -> Option<usize> {
    if tracks.is_empty() {
        return None;
    }
    tracks.iter().position(|t| language_matches(preferred, &t.language)).or(Some(0))
}

/// Idioma preferido a partir do idioma da UI (`en`, `pt-br`, `es`; o que o usuário escolheu para a interface ou
/// o do sistema, no Automático). Códigos ISO 639-2.
pub fn preferred_language(ui_language: &str) -> &'static str {
    match ui_language {
        "pt-br" => "por",
        "es" => "spa",
        _ => "eng",
    }
}

/// Compara códigos de idioma tolerando a forma curta (`pt`, `pt-BR`), a longa
/// (`por`) e as variantes legadas do ISO 639-2/B (`fre`, `ger`, `chi`…).
pub fn language_matches(preferred: &str, track: &str) -> bool {
    let p = language_key(preferred);
    let t = language_key(track);
    !p.is_empty() && !t.is_empty() && t != "und" && p == t
}

fn language_key(code: &str) -> String {
    let base = code.split(['-', '_']).next().unwrap_or("").trim().to_ascii_lowercase();
    match base.as_str() {
        "pt" => "por".into(),
        "en" => "eng".into(),
        "es" => "spa".into(),
        "fr" => "fra".into(),
        "de" => "deu".into(),
        "it" => "ita".into(),
        "ja" => "jpn".into(),
        "ko" => "kor".into(),
        "zh" => "zho".into(),
        "ru" => "rus".into(),
        // bibliográficos (B) -> terminológicos (T)
        "fre" => "fra".into(),
        "ger" => "deu".into(),
        "chi" => "zho".into(),
        "dut" => "nld".into(),
        "rum" => "ron".into(),
        "slo" => "slk".into(),
        "per" => "fas".into(),
        "alb" => "sqi".into(),
        "arm" => "hye".into(),
        "baq" => "eus".into(),
        "bur" => "mya".into(),
        "geo" => "kat".into(),
        "ice" => "isl".into(),
        "mac" => "mkd".into(),
        "tib" => "bod".into(),
        "wel" => "cym".into(),
        other => other.into(),
    }
}

/// De onde vem a legenda ativa.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Arquivo ao lado do vídeo (mais explícito que a faixa do container).
    External,
    /// Faixa embutida no container, pelo índice em `embedded`.
    Embedded(usize),
}

/// Decisão da fonte: externa carregada vence as faixas do container; sem
/// externa, a embutida escolhida pelo idioma do app/sistema.
pub fn choose_source(has_external: bool, embedded: &[Embedded], preferred: &str) -> Option<Source> {
    if has_external {
        return Some(Source::External);
    }
    pick(embedded, preferred).map(Source::Embedded)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(codec: SubtitleCodec, language: &str) -> SubtitleTrack {
        SubtitleTrack { index: 0, id: 1, language: language.into(), name: String::new(), codec }
    }

    fn sample(start: f64, end: f64, data: &[u8]) -> SubtitleSample {
        SubtitleSample { start, end, data: data.to_vec() }
    }

    fn embedded(language: &str) -> Embedded {
        Embedded { subs: Arc::new(Subtitles { cues: Vec::new(), path: String::new() }), language: language.into(), codec: "subrip".into() }
    }

    #[test]
    fn subrip_embutido_vira_cues_com_tempo_do_container() {
        let subs = from_payloads(&track(SubtitleCodec::SubRip, "eng"), &[sample(1.0, 2.5, b"hello\n"), sample(3.0, 4.0, b"world")]).expect("subrip");
        assert_eq!(subs.cue_at(1.5).map(|c| c.segments[0].text.as_str()), Some("hello"));
        let cue = subs.cue_at(3.2).expect("cue");
        assert_eq!((cue.start, cue.end), (3.0, 4.0));
    }

    #[test]
    fn webvtt_embutido_usa_o_parser_vtt() {
        let subs = from_payloads(&track(SubtitleCodec::WebVtt, "por"), &[sample(0.5, 1.0, b"<v Ana>ol\xc3\xa1")]).expect("vtt");
        assert_eq!(subs.cue_at(0.7).map(|c| c.segments[0].text.as_str()), Some("olá"));
    }

    #[test]
    fn ass_embutido_reconstroi_o_script_do_codec_private() {
        let header = b"[Script Info]\nPlayResX: 1920\nPlayResY: 1080\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Default,Arial,48,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,2,10,10,10,1\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";
        let subs = from_payloads(
            &track(SubtitleCodec::Ass { header: header.to_vec(), ssa: false }, "eng"),
            &[sample(1.0, 2.0, b"{\\an8}topo"), sample(3.0, 4.0, b"linha1\nlinha2")],
        )
        .expect("ass");
        assert_eq!(subs.cue_at(1.5).map(|c| c.segments[0].text.as_str()), Some("topo"));
        assert!(subs.cue_at(1.5).expect("cue").style.size < 0.05);
        assert_eq!(subs.cue_at(3.5).map(|c| c.segments[0].text.as_str()), Some("linha1\nlinha2"));
    }

    /// A Matroska block of an ASS track carries `ReadOrder,Layer,Style,Name,MarginL,MarginR,MarginV,Effect,Text`
    /// (no `Dialogue:` and no times): only the Text may reach the screen, with its own commas, `\N` and the
    /// line's style from the `CodecPrivate`.
    #[test]
    fn bloco_ass_do_matroska_mostra_so_o_texto() {
        let header = b"[Script Info]\nScriptType: v4.00+\nPlayResX: 1920\nPlayResY: 1080\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Default,Arial,48,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,2,10,10,10,1\nStyle: Sign,Arial,48,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,1,0,0,100,100,0,0,1,2,0,8,10,10,10,1\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";
        let subs = from_payloads(
            &track(SubtitleCodec::Ass { header: header.to_vec(), ssa: false }, "por"),
            &[
                sample(1.0, 2.0, "81,0,Default,,0,0,0,,Só mais nove.".as_bytes()),
                sample(3.0, 4.0, b"82,0,Default,Ana,0,0,0,,Sim, claro,\\Nagora{\\i1} mesmo"),
                sample(5.0, 6.0, b"83,1,Sign,,0,0,0,,Placa"),
            ],
        )
        .expect("ass");
        assert_eq!(subs.cue_at(1.5).map(|c| c.segments[0].text.as_str()), Some("Só mais nove."));
        let second: String = subs.cue_at(3.5).expect("cue").segments.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(second, "Sim, claro,\nagora mesmo");
        let sign = subs.cue_at(5.5).expect("cue");
        assert_eq!(sign.segments[0].text, "Placa");
        assert!(sign.style.italic, "the line's Style field picks the style from CodecPrivate");
        assert_eq!(sign.anchor.v, super::super::VAlign::Top);
    }

    /// SSA (`S_TEXT/SSA`): the same nine block fields, with `Marked` where ASS has `Layer`.
    #[test]
    fn bloco_ssa_do_matroska_mostra_so_o_texto() {
        let header = b"[Script Info]\nScriptType: v4.00\n\n[V4 Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, TertiaryColour, BackColour, Bold, Italic, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, AlphaLevel, Encoding\nStyle: Default,Arial,20,16777215,65535,65535,0,0,0,1,2,0,2,10,10,10,0,0\n\n[Events]\nFormat: Marked, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";
        let subs = from_payloads(
            &track(SubtitleCodec::Ass { header: header.to_vec(), ssa: true }, "eng"),
            &[sample(1.0, 2.0, b"1,Marked=0,Default,,0000,0000,0000,,Hello, there")],
        )
        .expect("ssa");
        assert_eq!(subs.cue_at(1.5).map(|c| c.segments[0].text.as_str()), Some("Hello, there"));
    }

    #[test]
    fn tx3g_embutido_usa_o_parser_proprio() {
        let mut data = 5u16.to_be_bytes().to_vec();
        data.extend_from_slice(b"ol\xc3\xa1");
        let subs = from_payloads(&track(SubtitleCodec::Tx3g, "por"), &[sample(2.0, 3.0, &data)]).expect("tx3g");
        assert_eq!(subs.cue_at(2.5).map(|c| c.segments[0].text.as_str()), Some("olá"));
    }

    #[test]
    fn codec_nao_suportado_falha_sem_panico() {
        assert!(from_payloads(&track(SubtitleCodec::Other("S_HDMV/PGS".into()), "eng"), &[]).is_err());
    }

    #[test]
    fn escolha_prefere_o_idioma_e_cai_na_primeira() {
        let tracks = vec![embedded("eng"), embedded("por"), embedded("spa")];
        assert_eq!(pick(&tracks, "por"), Some(1));
        assert_eq!(pick(&tracks, "pt-BR"), Some(1));
        assert_eq!(pick(&tracks, "fre"), Some(0), "sem correspondência: primeira");
        assert_eq!(pick(&[], "por"), None);
    }

    #[test]
    fn externa_vence_embutida() {
        let tracks = vec![embedded("por")];
        assert_eq!(choose_source(true, &tracks, "por"), Some(Source::External), "externa sempre ganha");
        assert_eq!(choose_source(false, &tracks, "por"), Some(Source::Embedded(0)));
        assert_eq!(choose_source(false, &[], "por"), None);
    }

    #[test]
    fn comparacao_de_idioma_tolera_formas() {
        assert!(language_matches("pt-BR", "por"));
        assert!(language_matches("por", "pt"));
        assert!(language_matches("eng", "en"));
        assert!(language_matches("deu", "ger"));
        assert!(!language_matches("por", "und"));
        assert!(!language_matches("", "por"));
    }
}
