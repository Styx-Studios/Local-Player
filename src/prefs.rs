//! As preferências do app (idioma, tema e a verificação de atualização ao abrir) num JSON pequeno na pasta de
//! config: `%APPDATA%\local-player-rs` no Windows, `$XDG_CONFIG_HOME/local-player-rs` ou
//! `~/.config/local-player-rs` fora dele. Só essas escolhas moram aqui.
//!
//! Ler é tolerante: arquivo ausente ou ilegível dá o padrão, e os valores gravados pelas versões até a 0.6.x
//! (`"lang": "Pt"`, ids de tema velhos) caem no equivalente — nunca impedem o app de abrir.
//!
//! The app can be open more than once over the same file, and a newer version may have written it: `store::Store`
//! writes only what changed in its own window, and keeps the rest as it is there.

use serde_json::Value;

use crate::i18n;
use crate::store::{Choices, Fields};

/// Where they are saved.
pub type Store = crate::store::Store<Prefs>;

/// O que o app lembra entre execuções.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prefs {
    /// `auto` (segue o sistema) ou um código de `i18n::LANGUAGES`. `lang` era o nome nas versões antigas.
    pub language: String,
    /// `system` (segue o sistema), `light` ou `dark`: os ids de `craft_icons::ThemeMode`.
    pub theme: String,
    /// Procurar uma release nova ao abrir o app. Ligada por padrão: a consulta do arranque roda e o prompt do
    /// updater abre se houver release nova. Desligada, a consulta não roda (o "Check for Updates…" das
    /// Configurações continua funcionando).
    pub check_updates_at_startup: bool,
}

fn auto_language() -> String {
    i18n::AUTO.to_string()
}

impl Default for Prefs {
    fn default() -> Self {
        Self { language: auto_language(), theme: craft_icons::ThemeMode::System.id().to_string(), check_updates_at_startup: true }
    }
}

impl Prefs {
    /// Preferências de um idioma e um modo (os testes montam o app com elas).
    #[cfg(test)]
    pub fn new(language: &str, theme: craft_icons::ThemeMode) -> Self {
        Self { language: language.to_string(), theme: theme.id().to_string(), check_updates_at_startup: true }
    }

    /// O modo de tema salvo; id desconhecido cai no Automático.
    pub fn mode(&self) -> craft_icons::ThemeMode {
        craft_icons::ThemeMode::from_id(&self.theme)
    }

    /// Os valores antigos no equivalente de hoje.
    fn normalized(mut self) -> Self {
        self.language = match self.language.as_str() {
            "Pt" => "pt-br".into(),
            "En" => "en".into(),
            "Es" => "es".into(),
            code if code == i18n::AUTO || i18n::LANGUAGES.contains(&code) => self.language,
            _ => auto_language(),
        };
        self.theme = self.mode().id().to_string();
        self
    }
}

impl Choices for Prefs {
    fn from_fields(fields: &Fields) -> Self {
        let default = Self::default();
        let text = |value: Option<&Value>| value.and_then(Value::as_str).map(str::to_owned);
        Self {
            language: text(fields.get("language").or_else(|| fields.get("lang"))).unwrap_or(default.language),
            theme: text(fields.get("theme")).unwrap_or(default.theme),
            check_updates_at_startup: fields.get("check_updates_at_startup").and_then(Value::as_bool).unwrap_or(default.check_updates_at_startup),
        }
        .normalized()
    }

    fn fields(&self) -> Vec<(&'static str, Value)> {
        let Self { language, theme, check_updates_at_startup } = self;
        vec![
            ("language", language.as_str().into()),
            ("theme", theme.as_str().into()),
            ("check_updates_at_startup", (*check_updates_at_startup).into()),
        ]
    }

    /// The versions up to 0.9.5 don't understand a file with both names.
    fn old_name(name: &str) -> Option<&'static str> {
        (name == "language").then_some("lang")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_icons::ThemeMode;
    use std::io::ErrorKind;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    fn scratch(name: &str) -> PathBuf {
        crate::scratch::folder(name).join("config.json")
    }

    fn load(path: &Path) -> Prefs {
        Store::open(path.to_path_buf()).saved().clone()
    }

    #[test]
    fn a_saved_choice_comes_back() {
        // The folder is made with the first save.
        let path = crate::scratch::folder("roundtrip").join("new").join("config.json");
        let prefs = Prefs::new("es", ThemeMode::Dark);
        let mut store = Store::open(path.clone());
        assert_eq!((store.saved(), store.is_pending(&prefs)), (&Prefs::default(), true));
        store.save(&prefs).expect("grava");
        assert!(!store.is_pending(&prefs));
        assert_eq!(load(&path), prefs);
    }

    #[test]
    fn a_missing_or_broken_file_gives_the_defaults() {
        assert_eq!(load(Path::new("/caminho/que/nao/existe.json")), Prefs::default());
        let path = scratch("broken");
        std::fs::write(&path, "{ isso não é json").expect("estraga");
        assert_eq!(load(&path), Prefs::default());
    }

    /// O config.json das versões até a 0.6.x abre com o mesmo idioma e tema.
    #[test]
    fn the_old_file_keeps_its_choices() {
        let path = scratch("old");
        std::fs::write(&path, r#"{"theme":"dark","lang":"Pt"}"#).expect("grava");
        assert_eq!(load(&path), Prefs::new("pt-br", ThemeMode::Dark));
        std::fs::write(&path, r#"{"theme":"PunkPrincess","lang":"Klingon"}"#).expect("grava");
        assert_eq!(load(&path), Prefs::default());
    }

    #[test]
    fn the_update_check_choice_comes_back() {
        let path = scratch("update-check");
        let mut prefs = Prefs::new("en", ThemeMode::Light);
        prefs.check_updates_at_startup = false;
        Store::open(path.clone()).save(&prefs).expect("grava");
        assert!(!load(&path).check_updates_at_startup);
    }

    /// Um config.json de antes da opção (sem o campo) abre com a verificação ao abrir ligada.
    #[test]
    fn an_old_file_without_the_update_check_opens_checking() {
        let path = scratch("old-update-check");
        std::fs::write(&path, r#"{"language":"es","theme":"dark"}"#).expect("grava");
        assert!(load(&path).check_updates_at_startup);
    }

    /// Two windows over the same file: each saves its own choice and keeps the other's.
    #[test]
    fn a_window_keeps_what_another_saved() {
        let path = scratch("two-windows");
        let start = Prefs::new("en", ThemeMode::Light);
        Store::open(path.clone()).save(&start).expect("a file");
        let (mut one, mut other) = (Store::open(path.clone()), Store::open(path.clone()));
        one.save(&Prefs { language: "es".into(), ..start.clone() }).expect("the language");
        other.save(&Prefs { check_updates_at_startup: false, ..start.clone() }).expect("the update check");
        let both = Prefs { check_updates_at_startup: false, ..Prefs::new("es", ThemeMode::Light) };
        assert_eq!(load(&path), both);
        // Again from the first, whose window never heard of the other's choice.
        one.save(&Prefs::new("es", ThemeMode::Dark)).expect("the theme");
        assert_eq!(load(&path), Prefs { theme: "dark".into(), ..both });
    }

    /// What this version doesn't know stays in the file until the person changes that very choice.
    #[test]
    fn what_a_newer_version_wrote_is_kept() {
        let path = scratch("newer");
        std::fs::write(&path, r#"{"language":"tlh","theme":"sepia","zoom":{"last":2}}"#).expect("a file");
        let on_disk = || serde_json::from_slice::<Value>(&std::fs::read(&path).expect("the file")).expect("JSON");
        let mut store = Store::open(path.clone());
        let mut prefs = store.saved().clone();
        assert_eq!(prefs, Prefs::default());
        prefs.check_updates_at_startup = false;
        store.save(&prefs).expect("saved");
        let mut expected = serde_json::json!({"language": "tlh", "theme": "sepia", "zoom": {"last": 2}, "check_updates_at_startup": false});
        assert_eq!(on_disk(), expected);
        prefs.theme = "dark".into();
        store.save(&prefs).expect("saved");
        expected["theme"] = "dark".into();
        assert_eq!(on_disk(), expected);
        prefs.language = "es".into();
        store.save(&prefs).expect("saved");
        expected["language"] = "es".into();
        assert_eq!(on_disk(), expected);
    }

    /// A choice that a newer version writes as something else is the default here, and spoils none of the others.
    #[test]
    fn a_choice_of_another_type_is_the_default_and_is_kept() {
        let path = scratch("other-type");
        std::fs::write(&path, r#"{"language":"es","theme":{"day":"sepia"},"check_updates_at_startup":false}"#).expect("a file");
        let mut prefs = Prefs { check_updates_at_startup: false, ..Prefs::new("es", ThemeMode::System) };
        assert_eq!(load(&path), prefs);
        let on_disk = || serde_json::from_slice::<Value>(&std::fs::read(&path).expect("the file")).expect("JSON");
        let mut store = Store::open(path.clone());
        prefs.language = "en".into();
        store.save(&prefs).expect("saved");
        assert_eq!(on_disk(), serde_json::json!({"language": "en", "theme": {"day": "sepia"}, "check_updates_at_startup": false}));
        assert!(!path.with_file_name("config.unreadable.json").exists());
        prefs.theme = "dark".into();
        store.save(&prefs).expect("saved");
        assert_eq!(on_disk()["theme"], "dark");
    }

    /// With both names of the language in the file, today's counts.
    #[test]
    fn the_language_counts_over_its_old_name() {
        let path = scratch("both-names");
        std::fs::write(&path, r#"{"lang":"Pt","language":"es","theme":"dark"}"#).expect("a file");
        assert_eq!(load(&path), Prefs::new("es", ThemeMode::Dark));
    }

    /// `lang` gives way to `language`, and only when the language changes.
    #[test]
    fn the_old_name_of_the_language_goes_with_the_next_choice() {
        let path = scratch("lang");
        std::fs::write(&path, r#"{"theme":"dark","lang":"Pt"}"#).expect("a file");
        let mut store = Store::open(path.clone());
        store.save(&Prefs::new("pt-br", ThemeMode::Light)).expect("the theme");
        assert_eq!(load(&path), Prefs::new("pt-br", ThemeMode::Light));
        store.save(&Prefs::new("es", ThemeMode::Light)).expect("the language");
        assert_eq!(load(&path), Prefs::new("es", ThemeMode::Light));
        assert!(!std::fs::read_to_string(&path).expect("the file").contains("\"lang\""));
    }

    /// Reading, merging and writing are one step for the other windows: with nothing between them, choices get lost.
    #[test]
    fn windows_that_save_at_the_same_time_lose_nothing() {
        let path = scratch("same-time");
        for round in 0..20 {
            let start = Prefs::new("en", ThemeMode::Light);
            std::fs::write(&path, r#"{"language":"en","theme":"light"}"#).expect("a file");
            let choices = [
                Prefs { language: "es".into(), ..start.clone() },
                Prefs { theme: "dark".into(), ..start.clone() },
                Prefs { check_updates_at_startup: false, ..start.clone() },
            ];
            let together = std::sync::Barrier::new(choices.len());
            std::thread::scope(|scope| {
                for choice in &choices {
                    scope.spawn(|| {
                        let mut store = Store::open(path.clone());
                        together.wait();
                        // On a slow disk the others may keep the file longer than a save waits.
                        let deadline = Instant::now() + Duration::from_secs(60);
                        while let Err(e) = store.save(choice) {
                            assert!(e.kind() == ErrorKind::TimedOut && Instant::now() < deadline, "{e}");
                        }
                    });
                }
            });
            let all = Prefs { check_updates_at_startup: false, ..Prefs::new("es", ThemeMode::Dark) };
            assert_eq!(load(&path), all, "round {round}");
        }
    }

    /// Settings nobody can understand are kept aside before the app writes its own over them.
    #[test]
    fn an_unreadable_file_is_kept_before_it_is_written_over() {
        let path = scratch("kept");
        std::fs::write(&path, "{ by hand, and wrong").expect("a file");
        let prefs = Prefs::new("es", ThemeMode::Dark);
        Store::open(path.clone()).save(&prefs).expect("saved");
        assert_eq!(load(&path), prefs);
        let kept = std::fs::read_to_string(path.with_file_name("config.unreadable.json")).expect("the copy");
        assert_eq!(kept, "{ by hand, and wrong");
    }

    /// A save that fails is still to be done, and the next one does it.
    #[test]
    fn a_save_that_failed_is_done_by_the_next_one() {
        let path = scratch("retry");
        // A folder where the file goes.
        std::fs::create_dir_all(&path).expect("a folder");
        let mut store = Store::with(path.clone(), Prefs::default());
        let mut prefs = Prefs { language: "es".into(), ..Prefs::default() };
        store.save(&prefs).expect_err("a folder is no file");
        assert!(store.is_pending(&prefs));
        std::fs::remove_dir(&path).expect("the folder goes");
        prefs.theme = "dark".into();
        store.save(&prefs).expect("saved");
        assert_eq!(load(&path), prefs);
    }
}
