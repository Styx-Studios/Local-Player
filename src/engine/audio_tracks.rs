//! Audio tracks of a container (dual-audio MKV/MP4): what the UI lists and which one plays first.
//!
//! The fork's sources decode every audio stream on its own (`MediaSource::audio_stream`); the
//! container's language, title and flags come with each stream (`StreamLabel`). The first stream to
//! play is chosen here, as a pure function the tests cover: the language the user picked last time
//! (so the next episode of a series keeps it), else the track flagged default, else the first one.

use filmcraft_media::MediaInfo;

/// One audio track, as the UI shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioTrackInfo {
    /// Language code as the container stores it (`por`, `en`, `pt-BR`); empty or `und` when undeclared.
    pub language: String,
    /// Track title (Matroska `Name`, MP4 handler name), already cleaned of generic handler names.
    pub title: String,
    /// Codec label (`AAC`, `AC-3`, `Opus`…).
    pub codec: String,
    pub channels: u32,
    pub default: bool,
    pub forced: bool,
}

impl AudioTrackInfo {
    /// Short text for the status line and the track button's hover: `por · Commentary · AC-3 5.1`.
    pub fn describe(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if declared(&self.language) {
            parts.push(self.language.clone());
        }
        if !self.title.is_empty() {
            parts.push(self.title.clone());
        }
        let layout = match self.channels {
            1 => " mono".to_owned(),
            2 => String::new(),
            6 => " 5.1".to_owned(),
            8 => " 7.1".to_owned(),
            0 => String::new(),
            n => format!(" {n}ch"),
        };
        if !self.codec.is_empty() || !layout.is_empty() {
            parts.push(format!("{}{layout}", self.codec).trim().to_owned());
        }
        parts.join(" · ")
    }
}

/// The audio tracks of an opened container, in stream order (index = stream number).
pub fn from_media(info: &MediaInfo) -> Vec<AudioTrackInfo> {
    info.audio_streams
        .iter()
        .map(|s| AudioTrackInfo {
            language: s.label.language.trim().to_owned(),
            title: clean_title(&s.label.title),
            codec: s.codec.clone(),
            channels: s.channels,
            default: s.label.default,
            forced: s.label.forced,
        })
        .collect()
}

/// The stream to start with: the preferred language (the user's last choice), else the track flagged
/// default, else stream 0. `preferred` empty = no remembered choice.
pub fn choose(tracks: &[AudioTrackInfo], preferred: &str) -> usize {
    if tracks.len() < 2 {
        return 0;
    }
    if declared(preferred)
        && let Some(i) = tracks.iter().position(|t| crate::subtitle::language_matches(preferred, &t.language))
    {
        return i;
    }
    // In MP4 every track is usually "enabled": the flag only decides when it is not on all of them.
    let flagged: Vec<usize> = tracks.iter().enumerate().filter(|(_, t)| t.default).map(|(i, _)| i).collect();
    if flagged.len() < tracks.len() { flagged.first().copied().unwrap_or(0) } else { 0 }
}

fn declared(language: &str) -> bool {
    let l = language.trim();
    !l.is_empty() && !l.eq_ignore_ascii_case("und")
}

/// MP4 handler names are often the muxer's, not a title (`SoundHandler`, `Core Media Audio`): those
/// are dropped so the list shows only what someone named.
fn clean_title(raw: &str) -> String {
    let title = raw.trim().trim_matches('\0').trim();
    let lower = title.to_ascii_lowercase();
    let generic = lower.contains("handler") || lower == "core media audio" || lower.starts_with("iso media file produced by");
    if generic { String::new() } else { title.to_owned() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(language: &str, default: bool) -> AudioTrackInfo {
        AudioTrackInfo { language: language.into(), title: String::new(), codec: "AAC".into(), channels: 2, default, forced: false }
    }

    #[test]
    fn lembrado_vence_default_que_vence_a_primeira() {
        let tracks = vec![track("jpn", false), track("por", true), track("eng", false)];
        assert_eq!(choose(&tracks, "eng"), 2, "the remembered language wins");
        assert_eq!(choose(&tracks, "pt-BR"), 1, "short and long codes match");
        assert_eq!(choose(&tracks, ""), 1, "no memory: the default flag");
        assert_eq!(choose(&tracks, "fra"), 1, "remembered language absent: the default flag");
        let all_default = vec![track("jpn", true), track("por", true)];
        assert_eq!(choose(&all_default, ""), 0, "a flag on every track says nothing: the first");
        assert_eq!(choose(&[track("por", false)], "eng"), 0);
        assert_eq!(choose(&[], "eng"), 0);
    }

    #[test]
    fn descricao_curta_e_titulo_generico_some() {
        let mut t = track("por", true);
        t.title = clean_title("Comentário");
        t.codec = "AC-3".into();
        t.channels = 6;
        assert_eq!(t.describe(), "por · Comentário · AC-3 5.1");
        assert_eq!(clean_title("SoundHandler"), "");
        assert_eq!(clean_title("Core Media Audio"), "");
        let und = AudioTrackInfo { language: "und".into(), title: String::new(), codec: "AAC".into(), channels: 2, default: false, forced: false };
        assert_eq!(und.describe(), "AAC");
    }

    #[test]
    fn faixas_saem_do_media_info_na_ordem_dos_streams() {
        let stream = |lang: &str, title: &str, default: bool| filmcraft_media::AudioStreamInfo {
            sample_rate: 48_000,
            channels: 2,
            codec: "AAC".into(),
            bits_per_sample: None,
            label: filmcraft_media::StreamLabel { language: lang.into(), title: title.into(), default, forced: false },
        };
        let info = MediaInfo {
            name: "x.mkv".into(),
            kind: filmcraft_media::MediaKind::Movie,
            duration: filmcraft_time::Tick::ZERO,
            video: None,
            audio_streams: vec![stream("jpn", "Japanese", false), stream("por", "Dublado", true)],
            container: "mkv".into(),
            start_timecode: None,
            file_size: None,
        };
        let tracks = from_media(&info);
        assert_eq!(tracks.iter().map(|t| (t.language.as_str(), t.title.as_str(), t.default)).collect::<Vec<_>>(), vec![
            ("jpn", "Japanese", false),
            ("por", "Dublado", true)
        ]);
    }
}
