//! Sessão do player: playlist, posição por faixa (retomada EXPLÍCITA — o play
//! abre sempre do começo; a posição salva só alimenta o botão "Retomar") e
//! preferências (volume/mute). Tudo na pasta de config do app
//! (`%APPDATA%\local-player-rs` no Windows, `~/.config/local-player-rs` fora).
//!
//! Falha de leitura não derruba nada (volta ao default). More than one window may have the same three files open: each
//! writes only what changed in it (`store.rs`), so the last one to close doesn't undo what the others kept. The list of
//! files is one choice: of two windows that change it, the last one's stays.

use std::collections::{HashMap, HashSet};
use std::io::Result;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::files::Care;
use crate::store::{self, Choices, Fields, Store};

/// Playlist da sessão.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Playlist {
    pub files: Vec<String>,
    /// Altura do painel `Itens` depois de um resize manual; `None` = altura do
    /// conteúdo (o painel acompanha a lista). A UI valida a faixa ao desenhar.
    pub panel_height: Option<f32>,
}

impl Choices for Playlist {
    fn from_fields(fields: &Fields) -> Self {
        let files = fields.get("files").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        let height = fields.get("panel_height").and_then(Value::as_f64).map(|h| h as f32);
        Self {
            files: files.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
            // json editado à mão: altura inválida volta para "automática".
            panel_height: height.filter(|h| h.is_finite() && *h > 0.0),
        }
    }

    fn fields(&self) -> Vec<(&'static str, Value)> {
        let Self { files, panel_height } = self;
        vec![("files", files.as_slice().into()), ("panel_height", panel_height.map_or(Value::Null, Value::from))]
    }
}

/// Preferências do player.
#[derive(Debug, Clone, PartialEq)]
pub struct Prefs {
    pub volume: f64,
    pub muted: bool,
    /// Language of the audio track the user picked last (A key): the next file with several audio
    /// tracks starts on that language when it has it. Empty = none picked yet.
    pub audio_language: String,
}

impl Default for Prefs {
    fn default() -> Self {
        Self { volume: 100.0, muted: false, audio_language: String::new() }
    }
}

impl Choices for Prefs {
    fn from_fields(fields: &Fields) -> Self {
        let default = Self::default();
        Self {
            volume: fields.get("volume").and_then(Value::as_f64).unwrap_or(default.volume).clamp(0.0, 100.0),
            muted: fields.get("muted").and_then(Value::as_bool).unwrap_or(default.muted),
            audio_language: fields.get("audio_language").and_then(Value::as_str).map_or(default.audio_language, str::to_owned),
        }
    }

    fn fields(&self) -> Vec<(&'static str, Value)> {
        let Self { volume, muted, audio_language } = self;
        vec![("volume", (*volume).into()), ("muted", (*muted).into()), ("audio_language", audio_language.as_str().into())]
    }
}

pub fn playlist(folder: &Path) -> Store<Playlist> {
    Store::open(folder.join("playlist.json"))
}

pub fn prefs(folder: &Path) -> Store<Prefs> {
    Store::open(folder.join("player.json"))
}

/// Cap do resume (o banco é derivado, não crítico).
const MAX_ENTRIES: usize = 200;

/// The field of `resume.json` with the positions: path → seconds where it stopped.
const POSITIONS: &str = "positions";

/// Where each file stopped, as this window knows it.
#[derive(Debug)]
pub struct Positions {
    file: PathBuf,
    /// As the file had them when this window last read or wrote it.
    saved: HashMap<String, f64>,
    /// What this window has to write yet.
    pending: HashMap<String, f64>,
    /// The files this window played: the last ones to go when there are too many.
    mine: HashSet<String>,
}

impl Positions {
    pub fn open(folder: &Path) -> Self {
        let file = folder.join("resume.json");
        Self { saved: seconds(&store::fields(&file)), file, pending: HashMap::new(), mine: HashSet::new() }
    }

    pub fn of(&self, media: &str) -> Option<f64> {
        self.pending.get(media).or_else(|| self.saved.get(media)).copied()
    }

    /// Lembra a posição de `media`. Só MEMÓRIA — persistir é com [`Self::save`]
    /// (a UI decide quando tocar o disco; write a cada tick de posição era
    /// stutter na thread da UI).
    pub fn remember(&mut self, media: &str, secs: f64) {
        let secs = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
        self.mine.insert(media.to_owned());
        if self.saved.get(media) == Some(&secs) {
            self.pending.remove(media);
        } else {
            self.pending.insert(media.to_owned(), secs);
        }
    }

    /// Writes the positions that this window remembered since its last save; those of the other windows stay. After an
    /// error they are still to be written, with the next ones.
    pub fn save(&mut self, care: Care) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let (pending, mine) = (&self.pending, &self.mine);
        let written = store::update(&self.file, care, |fields, _| {
            let mut all = match fields.remove(POSITIONS) {
                Some(Value::Object(all)) => all,
                _ => Fields::new(),
            };
            all.extend(pending.iter().map(|(media, secs)| (media.clone(), Value::from(*secs))));
            forget_the_excess(&mut all, mine);
            fields.insert(POSITIONS.into(), all.into());
        })?;
        self.saved = seconds(&written);
        self.pending.clear();
        Ok(())
    }
}

fn seconds(fields: &Fields) -> HashMap<String, f64> {
    let all = fields.get(POSITIONS).and_then(Value::as_object);
    all.into_iter().flatten().filter_map(|(media, secs)| Some((media.clone(), secs.as_f64()?))).collect()
}

/// Down to [`MAX_ENTRIES`]. First go the files that ended (0 is the same as nothing saved) and then the others, in no
/// order (no date is kept), and only after them what this window played.
fn forget_the_excess(all: &mut Fields, mine: &HashSet<String>) {
    let excess = all.len().saturating_sub(MAX_ENTRIES);
    if excess == 0 {
        return;
    }
    // A `HashSet` first, whose order is another each time: by name, the same folders would always lose theirs.
    let shuffled: HashSet<&String> = all.keys().collect();
    let mut order: Vec<&String> = shuffled.into_iter().collect();
    order.sort_by_key(|media| (mine.contains(*media), all[*media].as_f64() != Some(0.0)));
    let gone: Vec<String> = order.into_iter().take(excess).cloned().collect();
    for media in gone {
        all.remove(&media);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::folder;
    use serde_json::json;

    fn on_disk(folder: &Path, name: &str) -> Value {
        serde_json::from_slice(&std::fs::read(folder.join(name)).expect("the file")).expect("JSON")
    }

    #[test]
    fn a_position_comes_back() {
        let folder = folder("positions").join("new");
        let mut positions = Positions::open(&folder);
        assert_eq!(positions.of("/a.mkv"), None);
        positions.remember("/a.mkv", 12.5);
        // Entrada inválida vira 0, nunca NaN.
        positions.remember("/nan.mkv", f64::NAN);
        assert_eq!((positions.of("/a.mkv"), positions.of("/nan.mkv")), (Some(12.5), Some(0.0)));
        assert!(!folder.exists(), "remembering writes nothing");
        positions.save(Care::Sure).expect("saved");
        let again = Positions::open(&folder);
        assert_eq!((again.of("/a.mkv"), again.of("/nan.mkv")), (Some(12.5), Some(0.0)));
    }

    /// The file of the 0.9.5 opens, and what this version writes is the same for it.
    #[test]
    fn the_files_are_the_ones_of_the_older_versions() {
        let folder = folder("older");
        std::fs::write(folder.join("resume.json"), r#"{"positions":{"/a.mkv":7.25}}"#).expect("a file");
        std::fs::write(folder.join("player.json"), r#"{"volume":40,"muted":true}"#).expect("a file");
        std::fs::write(folder.join("playlist.json"), r#"{"files":["/a.mkv"],"panel_height":120.5}"#).expect("a file");
        let mut positions = Positions::open(&folder);
        assert_eq!(positions.of("/a.mkv"), Some(7.25));
        assert_eq!(*prefs(&folder).saved(), Prefs { volume: 40.0, muted: true, audio_language: String::new() });
        assert_eq!(*playlist(&folder).saved(), Playlist { files: vec!["/a.mkv".into()], panel_height: Some(120.5) });
        positions.remember("/b.mkv", 3.0);
        positions.save(Care::Sure).expect("saved");
        assert_eq!(on_disk(&folder, "resume.json"), json!({"positions": {"/a.mkv": 7.25, "/b.mkv": 3.0}}));
        let mut list = playlist(&folder);
        list.save(&Playlist { files: vec!["/b.mkv".into()], panel_height: None }).expect("saved");
        assert_eq!(on_disk(&folder, "playlist.json"), json!({"files": ["/b.mkv"], "panel_height": null}));
    }

    #[test]
    fn what_cannot_be_read_is_the_default() {
        let folder = folder("default");
        assert_eq!((prefs(&folder).saved(), playlist(&folder).saved()), (&Prefs::default(), &Playlist::default()));
        std::fs::write(folder.join("player.json"), r#"{"volume":"loud","muted":true}"#).expect("a file");
        std::fs::write(folder.join("playlist.json"), r#"{"files":["/a.mkv",3],"panel_height":-4}"#).expect("a file");
        std::fs::write(folder.join("resume.json"), "{ by hand, and wrong").expect("a file");
        assert_eq!(*prefs(&folder).saved(), Prefs { muted: true, ..Prefs::default() });
        assert_eq!(*playlist(&folder).saved(), Playlist { files: vec!["/a.mkv".into()], panel_height: None });
        assert_eq!(Positions::open(&folder).of("/a.mkv"), None);
        std::fs::write(folder.join("player.json"), r#"{"volume":4000}"#).expect("a file");
        assert_eq!(prefs(&folder).saved().volume, 100.0);
    }

    /// Two windows, each with its own film: whichever closes last, both positions stay.
    #[test]
    fn a_window_keeps_the_positions_of_another() {
        let folder = folder("two-windows");
        let (mut one, mut other) = (Positions::open(&folder), Positions::open(&folder));
        one.remember("/one.mkv", 100.0);
        other.remember("/other.mkv", 200.0);
        one.save(Care::Sure).expect("saved");
        other.save(Care::Quick).expect("saved");
        let all = Positions::open(&folder);
        assert_eq!((all.of("/one.mkv"), all.of("/other.mkv")), (Some(100.0), Some(200.0)));
        // The first one saw the same file long ago, and says nothing new of it: the newer position of the other stays.
        other.remember("/one.mkv", 150.0);
        other.save(Care::Sure).expect("saved");
        one.remember("/third.mkv", 1.0);
        one.save(Care::Sure).expect("saved");
        assert_eq!(Positions::open(&folder).of("/one.mkv"), Some(150.0));
        assert_eq!(one.of("/other.mkv"), Some(200.0), "what the file has now is known here too");
    }

    /// Volume and mute, each changed in a window of its own.
    #[test]
    fn a_window_keeps_the_volume_of_another() {
        let folder = folder("volume");
        let (mut one, mut other) = (prefs(&folder), prefs(&folder));
        one.save(&Prefs { volume: 30.0, ..Prefs::default() }).expect("saved");
        other.save(&Prefs { muted: true, ..Prefs::default() }).expect("saved");
        assert_eq!(*prefs(&folder).saved(), Prefs { volume: 30.0, muted: true, audio_language: String::new() });
    }

    /// What a newer version keeps in the files is there after this one writes them.
    #[test]
    fn what_a_newer_version_wrote_is_kept() {
        let folder = folder("newer");
        std::fs::write(folder.join("resume.json"), r#"{"positions":{"/a.mkv":{"at":4,"seen":9}},"version":2}"#).expect("a file");
        std::fs::write(folder.join("player.json"), r#"{"volume":40,"speed":1.5}"#).expect("a file");
        let mut positions = Positions::open(&folder);
        assert_eq!(positions.of("/a.mkv"), None);
        positions.remember("/b.mkv", 3.0);
        positions.save(Care::Sure).expect("saved");
        assert_eq!(on_disk(&folder, "resume.json"), json!({"positions": {"/a.mkv": {"at": 4, "seen": 9}, "/b.mkv": 3.0}, "version": 2}));
        let mut store = prefs(&folder);
        store.save(&Prefs { volume: 50.0, ..Prefs::default() }).expect("saved");
        assert_eq!(on_disk(&folder, "player.json"), json!({"volume": 50.0, "speed": 1.5}));
    }

    /// A file nobody can understand is kept aside before positions are written over it.
    #[test]
    fn an_unreadable_file_is_kept_aside() {
        let folder = folder("unreadable");
        std::fs::write(folder.join("resume.json"), "{ cut in the mid").expect("a file");
        let mut positions = Positions::open(&folder);
        positions.remember("/a.mkv", 5.0);
        positions.save(Care::Quick).expect("saved");
        assert_eq!(Positions::open(&folder).of("/a.mkv"), Some(5.0));
        assert_eq!(std::fs::read_to_string(folder.join("resume.unreadable.json")).expect("the copy"), "{ cut in the mid");
    }

    /// The file has a limit, and what this window played is the last to go.
    #[test]
    fn too_many_positions_go_the_finished_first_and_this_windows_last() {
        let folder = folder("limit");
        let mut others = Positions::open(&folder);
        for n in 0..MAX_ENTRIES {
            others.remember(&format!("/{n}.mkv"), if n < 5 { 0.0 } else { 9.0 });
        }
        others.save(Care::Sure).expect("saved");
        let mut mine = Positions::open(&folder);
        for n in 0..10 {
            mine.remember(&format!("/mine {n}.mkv"), 1.0);
        }
        mine.save(Care::Sure).expect("saved");
        let all = Positions::open(&folder);
        assert_eq!(all.saved.len(), MAX_ENTRIES);
        assert!((0..10).all(|n| all.of(&format!("/mine {n}.mkv")).is_some()), "this window's");
        assert!((0..5).all(|n| all.of(&format!("/{n}.mkv")).is_none()), "the finished");
        assert_eq!((5..MAX_ENTRIES).filter(|n| all.of(&format!("/{n}.mkv")).is_none()).count(), 5);
    }

    /// A save that another window (or a program that holds the file) got in the way of is done by the next one, and the
    /// one of every few seconds does not wait for it.
    #[test]
    fn a_save_that_failed_is_done_by_the_next_one() {
        let folder = folder("retry");
        let mut positions = Positions::open(&folder);
        positions.remember("/a.mkv", 5.0);
        let other = std::fs::File::options().create(true).truncate(false).write(true).open(folder.join("resume.lock")).expect("the lock's file");
        other.lock().expect("another window is saving");
        let started = std::time::Instant::now();
        let busy = positions.save(Care::Quick).expect_err("it is taken");
        assert!(started.elapsed() < std::time::Duration::from_millis(400), "{:?}", started.elapsed());
        assert_eq!(busy.kind(), std::io::ErrorKind::TimedOut);
        positions.save(Care::Sure).expect_err("it is still taken");
        assert_eq!(positions.of("/a.mkv"), Some(5.0));
        drop(other);
        positions.save(Care::Quick).expect("saved");
        assert_eq!(Positions::open(&folder).of("/a.mkv"), Some(5.0));
    }

    /// Windows that save at the same moment lose nothing of each other.
    #[test]
    fn windows_that_save_at_the_same_time_lose_nothing() {
        let folder = folder("same-time");
        for round in 0..10 {
            let together = std::sync::Barrier::new(4);
            std::thread::scope(|scope| {
                for window in 0..4 {
                    let (together, folder) = (&together, &folder);
                    scope.spawn(move || {
                        let mut positions = Positions::open(folder);
                        positions.remember(&format!("/{round}-{window}.mkv"), 1.0);
                        together.wait();
                        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
                        while let Err(e) = positions.save(Care::Sure) {
                            assert!(e.kind() == std::io::ErrorKind::TimedOut && std::time::Instant::now() < deadline, "{e}");
                        }
                    });
                }
            });
        }
        assert_eq!(Positions::open(&folder).saved.len(), 40);
    }
}
