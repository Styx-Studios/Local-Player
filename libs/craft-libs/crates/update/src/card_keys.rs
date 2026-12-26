//! The keyboard around the modal cards (the offer of an update, the result of a check).
//!
//! [`egui::Modal`] keeps the pointer and the focus off the app behind it, not the keys: whoever reads
//! `i.events`, `key_pressed` or `consume_key` still gets them, and with nothing focused an app's
//! "nobody is typing" guard lets its shortcuts through. So [`CardKeys`], an egui plugin, takes the
//! keyboard out of the input at the start of each pass, before `App::logic`, in the window whose top
//! modal is one of the cards, and [`with_keys`] gives it back to the card alone while it is drawn. By
//! then egui has read the pass's Tab, arrows and Esc for the focus and noted which keys are down, so
//! Tab still walks the card and a key that goes up is never missed.
//!
//! It also knows when the person last used the keyboard or a mouse button, in any window, for the
//! cards nobody asked for ([`wait_for_pause`]).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Context, Event, Id, ImeEvent, Key, LayerId, Order, ViewportId};

/// How long the keyboard and the mouse buttons rest before a card nobody asked for shows up.
const PAUSE: Duration = Duration::from_secs(2);

/// How long a mouse button counts as down with no word from the pointer. Its release can get lost (a
/// drag that ends in another program), and then nothing else would say it is up.
const HELD: Duration = Duration::from_secs(30);

/// The id of the offer's card.
pub(crate) fn offer_card() -> Id {
    Id::unique("craft_update.startup_prompt")
}

/// The id of the card with a check's result.
pub(crate) fn result_card() -> Id {
    Id::unique("craft_update.check_result")
}

/// The layer an [`egui::Modal`] of this id is drawn in.
fn layer(card: Id) -> LayerId {
    LayerId::new(Order::Foreground, card)
}

/// Registers the plugin, once per context; it acts from the next pass on.
pub(crate) fn install(ctx: &Context) {
    ctx.plugin_or_default::<CardKeys>();
}

/// How long until the person has paused, in every window: `None` when they already have. With a
/// mouse button down or a composition open there is no telling, so the answer is when to ask again.
pub(crate) fn wait_for_pause(ctx: &Context) -> Option<Duration> {
    ctx.plugin_or_default::<CardKeys>().lock().wait(Instant::now())
}

/// Whether one of the cards is up, in any window.
pub(crate) fn card_up(ctx: &Context) -> bool {
    ctx.plugin_or_default::<CardKeys>().lock().windows.values().any(|w| w.card.is_some())
}

/// Draws a card with the keys that are its own in the input, and leaves the app's input as it was.
/// They are the keys pressed in this pass while the card was already the top modal: any other time
/// (its first pass, a modal of the app's above it) it sees no keyboard at all.
pub(crate) fn with_keys<R>(ctx: &Context, card: Id, draw: impl FnOnce() -> R) -> R {
    let plugin = ctx.plugin_or_default::<CardKeys>();
    let viewport = ctx.viewport_id();
    let keys = match plugin.lock().windows.get_mut(&viewport) {
        Some(window) if window.card == Some(layer(card)) => {
            window.copying = window.keys.iter().any(|e| matches!(e, Event::Copy | Event::Cut));
            std::mem::take(&mut window.keys)
        }
        _ => Vec::new(),
    };
    let app = ctx.input_mut(|i| {
        let app = i.events.clone();
        i.events.retain(|e| !is_typing(e));
        i.events.extend(keys);
        app
    });
    let drawn = draw();
    ctx.input_mut(|i| i.events = app);
    drawn
}

/// What a card keeps from the app. Not a key that goes up nor a change of modifiers, or the app would
/// be left with a tool or a menu held down; nor the empty preedit that says a composition is over.
fn is_typing(event: &Event) -> bool {
    match event {
        Event::Text(_) | Event::Paste(_) | Event::PasteImage(_) | Event::MiddleClickPaste { .. } | Event::Copy | Event::Cut => true,
        Event::Key { pressed, .. } => *pressed,
        Event::Ime(ImeEvent::Preedit { text, .. }) => !text.is_empty(),
        Event::Ime(_) => true,
        _ => false,
    }
}

/// Whether the person is at the keyboard or the mouse buttons (moving the pointer or scrolling isn't).
fn is_use(event: &Event) -> bool {
    is_typing(event) || matches!(event, Event::Key { .. } | Event::ModifiersChanged(_) | Event::Ime(_) | Event::PointerButton { .. })
}

/// Whether a key writes nothing by itself, so that a text right after it is another key's.
fn writes_nothing(key: Key) -> bool {
    use Key::{AltLeft, AltRight, ControlLeft, ControlRight, ShiftLeft, ShiftRight, SuperLeft, SuperRight};
    matches!(key, ShiftLeft | ShiftRight | ControlLeft | ControlRight | AltLeft | AltRight | SuperLeft | SuperRight)
        || matches!(key, Key::Escape | Key::Enter | Key::Tab | Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight)
}

/// One window (egui viewport).
#[derive(Default)]
struct Window {
    /// The card on top of everything in it, as this pass began.
    card: Option<LayerId>,
    /// This pass's keyboard, kept for that card.
    keys: Vec<Event>,
    /// The card was given a copy in this pass (the error on it can be selected).
    copying: bool,
    /// Keys that went down under a card and are still down: their repeats are nobody's, or holding
    /// the Esc that closes the card would also cancel what is behind it.
    spent: HashSet<Key>,
    /// A mouse button is down, and when the pointer was last heard of.
    pressing: Option<Instant>,
    /// An input method has a composition open.
    composing: bool,
}

impl Window {
    /// Takes from `events` what isn't the app's. True when it took something.
    fn filter(&mut self, events: &mut Vec<Event>) -> bool {
        let (under_card, all) = (self.card.is_some(), events.len());
        if !under_card && self.spent.is_empty() {
            return false;
        }
        // The text of a repeat that was dropped comes right after it.
        let mut text_of_repeat = false;
        events.retain(|event| {
            let after_repeat = std::mem::take(&mut text_of_repeat);
            match event {
                Event::Key { key, pressed: false, .. } => {
                    self.spent.remove(key);
                    true
                }
                Event::Key { key, repeat, .. } if under_card => {
                    self.spent.insert(*key);
                    // A repeat never answers the card: the key may have gone down before it came up.
                    if !repeat {
                        self.keys.push(event.clone());
                    }
                    false
                }
                Event::Key { key, repeat: true, .. } if self.spent.contains(key) => {
                    text_of_repeat = !writes_nothing(*key);
                    false
                }
                Event::Key { key, .. } => {
                    self.spent.remove(key);
                    true
                }
                Event::Text(_) if after_repeat => false,
                typing if under_card && is_typing(typing) => {
                    self.keys.push(event.clone());
                    false
                }
                _ => true,
            }
        });
        events.len() != all
    }
}

#[derive(Default)]
struct CardKeys {
    windows: HashMap<ViewportId, Window>,
    /// When the person last used the keyboard or a mouse button.
    last_use: Option<Instant>,
}

impl CardKeys {
    /// Reads the input of the pass that begins (or, when it registers in the middle of one, runs).
    fn note_use(&mut self, viewport: ViewportId, input: &egui::InputState) {
        // A window that closed takes its held button along.
        self.windows.retain(|id, _| *id == viewport || input.raw.viewports.contains_key(id));
        let window = self.windows.entry(viewport).or_default();
        for event in &input.events {
            match event {
                Event::Ime(ime) => window.composing = matches!(ime, ImeEvent::Preedit { text, .. } if !text.is_empty()),
                Event::WindowFocused(false) => window.composing = false,
                _ => {}
            }
        }
        let pointer = |e: &Event| matches!(e, Event::PointerMoved(_) | Event::PointerButton { .. });
        if !input.pointer.any_down() {
            window.pressing = None;
        } else if window.pressing.is_none() || input.events.iter().any(pointer) {
            window.pressing = Some(Instant::now());
        }
        if input.events.iter().any(is_use) {
            self.last_use = Some(Instant::now());
        }
    }

    fn wait(&self, now: Instant) -> Option<Duration> {
        if self.windows.values().any(|w| w.composing || w.pressing.is_some_and(|heard| now.saturating_duration_since(heard) < HELD)) {
            return Some(PAUSE);
        }
        let rested = now.saturating_duration_since(self.last_use?);
        PAUSE.checked_sub(rested).filter(|left| !left.is_zero())
    }
}

impl egui::Plugin for CardKeys {
    fn debug_name(&self) -> &'static str {
        "craft_update card keys"
    }

    fn setup(&mut self, ctx: &Context) {
        let viewport = ctx.viewport_id();
        ctx.input(|i| self.note_use(viewport, i));
        // egui copies the text selected in a label at the end of the pass, if it still finds the event:
        // a callback, unlike this plugin's own `on_end_pass`, runs right before that, after the whole app.
        ctx.on_end_pass(
            "craft_update card copy",
            Arc::new(|ui| {
                let ctx = ui.ctx();
                let viewport = ctx.viewport_id();
                let copying = ctx.with_plugin(|p: &mut CardKeys| p.windows.get_mut(&viewport).is_some_and(|w| std::mem::take(&mut w.copying)));
                if copying == Some(true) {
                    ctx.input_mut(|i| i.events.push(Event::Copy));
                }
            }),
        );
    }

    fn on_begin_pass(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx();
        let viewport = ctx.viewport_id();
        // Each window has its own: the others keep their keyboard, as they keep their mouse.
        let card = ctx.memory(|m| m.top_modal_layer()).filter(|top| [offer_card(), result_card()].map(layer).contains(top));
        ctx.input_mut(|i| {
            self.note_use(viewport, i);
            let window = self.windows.entry(viewport).or_default();
            window.card = card;
            window.keys.clear();
            window.copying = false;
            if window.filter(&mut i.events) {
                i.raw.events.clone_from(&i.events);
            }
            // Lost with the focus of the window, not let go.
            window.spent.retain(|key| i.keys_down.contains(key));
        });
    }
}

/// Lets `time` go by since the person last did something (tests).
#[cfg(test)]
pub(crate) fn rest(ctx: &Context, time: Duration) {
    let plugin = ctx.plugin_or_default::<CardKeys>();
    let mut plugin = plugin.lock();
    plugin.last_use = plugin.last_use.and_then(|at| at.checked_sub(time));
    for window in plugin.windows.values_mut() {
        window.pressing = window.pressing.and_then(|at| at.checked_sub(time));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialog::{CheckResultDialog, CheckResultResponse, StartupPrompt, StartupPromptResponse};
    use crate::release::Release;
    use crate::suite::PHOTOCRAFT;
    use crate::updater::Status;
    use egui::{Modifiers, PointerButton, RawInput, Rect, ViewportInfo, pos2, vec2};

    fn event(key: Key, pressed: bool) -> Event {
        Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE }
    }

    fn press(key: Key) -> Event {
        event(key, true)
    }

    /// A key that goes down and up again.
    fn tap(key: Key) -> Vec<Event> {
        vec![event(key, true), event(key, false)]
    }

    fn prompt() -> StartupPrompt {
        let release = Release { tag: "v9.0.0".into(), version: crate::version::parse("9.0.0"), ..Release::default() };
        let mut prompt = StartupPrompt::new(&PHOTOCRAFT, release, "0.1.0");
        prompt.is_self_updating = true;
        prompt
    }

    /// A card and whether it is still up: the offer or the result of a check, with its last answer.
    enum Card {
        Offer(Box<StartupPrompt>, StartupPromptResponse),
        Result(Status, CheckResultResponse),
    }

    impl Card {
        fn offer() -> Self {
            Card::Offer(Box::new(prompt()), StartupPromptResponse::Pending)
        }

        fn result() -> Self {
            Card::Result(Status::Failed("no network".into()), CheckResultResponse::None)
        }

        fn show(&mut self, ctx: &Context) {
            match self {
                Card::Offer(prompt, answer) if *answer == StartupPromptResponse::Pending => *answer = prompt.show(ctx),
                Card::Result(status, answer) if *answer == CheckResultResponse::None => {
                    *answer = CheckResultDialog::new(&PHOTOCRAFT, "0.1.0").show(ctx, status);
                }
                _ => {}
            }
        }

        fn is_up(&self) -> bool {
            matches!(self, Card::Offer(_, StartupPromptResponse::Pending) | Card::Result(_, CheckResultResponse::None))
        }

        fn is_closed(&self) -> bool {
            matches!(self, Card::Offer(_, StartupPromptResponse::Later) | Card::Result(_, CheckResultResponse::Close))
        }
    }

    /// An app that reads the raw input and has a text field, focused whenever no card is up, and a card,
    /// drawn before the app or after it.
    struct Scene {
        ctx: Context,
        card_first: bool,
        /// The app takes the keys it reads, as a shortcut does; otherwise it leaves them in the input.
        takes: bool,
        text: String,
        heard: Vec<Event>,
        card: Option<Card>,
        copied: Vec<String>,
    }

    impl Scene {
        fn new(card_first: bool) -> Self {
            let ctx = Context::default();
            ctx.global_style_mut(|style| style.animation_time = 0.0);
            let mut scene = Self { ctx, card_first, takes: true, text: String::new(), heard: Vec::new(), card: None, copied: Vec::new() };
            scene.frame(Vec::new());
            scene
        }

        /// With `card` up and drawn twice: an area only measures itself the first time.
        fn with(card: Card, card_first: bool) -> Self {
            let mut scene = Self::new(card_first);
            scene.card = Some(card);
            scene.frame(Vec::new());
            scene.frame(Vec::new());
            scene.heard.clear();
            scene
        }

        fn frame(&mut self, events: Vec<Event>) -> egui::FullOutput {
            let Self { ctx, card_first, takes, text, heard, card, copied } = self;
            let screen_rect = Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 480.0)));
            let mut output = ctx.run_ui(RawInput { screen_rect, events, ..RawInput::default() }, |ui| {
                if *card_first && let Some(card) = card {
                    card.show(ui.ctx());
                }
                let field = ui.text_edit_singleline(text);
                if !card.as_ref().is_some_and(Card::is_up) {
                    field.request_focus();
                }
                ui.input_mut(|i| {
                    let raw = i.raw.events.iter().filter(|e| is_typing(e)).count();
                    assert_eq!(raw, i.events.iter().filter(|e| is_typing(e)).count(), "`raw.events` tells another story");
                    heard.extend(i.events.iter().filter(|e| !matches!(e, Event::PointerMoved(_) | Event::PointerButton { .. })).cloned());
                    for key in [Key::Enter, Key::Space, Key::Escape, Key::Tab] {
                        if *takes {
                            i.consume_key(Modifiers::NONE, key);
                        }
                    }
                });
                if !*card_first && let Some(card) = card {
                    card.show(ui.ctx());
                }
            });
            output.textures_delta.clear();
            for command in &output.platform_output.commands {
                if let egui::OutputCommand::CopyText(text) = command {
                    copied.push(text.clone());
                }
            }
            output
        }

        fn up(&self) -> bool {
            self.card.as_ref().is_some_and(Card::is_up)
        }
    }

    /// Every card, drawn before the app and after it.
    fn scenes() -> impl Iterator<Item = (String, Scene)> {
        [(Card::offer as fn() -> Card, "offer"), (Card::result, "result")]
            .into_iter()
            .flat_map(|(card, name)| [true, false].map(|card_first| (format!("{name}, drawn first: {card_first}"), Scene::with(card(), card_first))))
    }

    #[test]
    fn nothing_typed_passes_a_card() {
        let image = Arc::new(egui::ColorImage::filled([1, 1], egui::Color32::RED));
        let preedit = |text: &str| Event::Ime(ImeEvent::Preedit { text: text.into(), active_range_chars: None });
        for (what, mut scene) in scenes() {
            for typed in [
                Event::Text("a".into()),
                Event::Paste("pasted".into()),
                Event::PasteImage(Arc::clone(&image)),
                Event::MiddleClickPaste { pos: pos2(20.0, 10.0), text: "middle".into() },
                Event::Copy,
                Event::Cut,
                preedit("ni"),
                Event::Ime(ImeEvent::Commit("你".into())),
                press(Key::A),
                press(Key::Delete),
                press(Key::Tab),
                press(Key::ArrowDown),
            ] {
                scene.frame(vec![typed.clone()]);
                assert_eq!(scene.heard, [], "{what}: {typed:?} reached the app");
                assert!(scene.up(), "{what}: {typed:?} answered the card");
            }
            assert_eq!(scene.text, "", "{what}");
            // What ends something does pass: a key that goes up, the modifiers, a composition that is over.
            let ends = [event(Key::A, false), Event::ModifiersChanged(Modifiers::NONE), preedit("")];
            scene.frame(ends.to_vec());
            assert_eq!(scene.heard, ends, "{what}");
        }
    }

    /// The app reads (and takes) Enter, Space and Esc itself, before the card is drawn or after.
    #[test]
    fn enter_space_and_esc_answer_the_card_and_nobody_else() {
        for key in [Key::Enter, Key::Space, Key::Escape] {
            for (what, mut scene) in scenes() {
                // To the X, which both cards have first. Esc needs no focus.
                if key != Key::Escape {
                    scene.frame(tap(Key::Tab));
                }
                scene.heard.clear();
                scene.frame(vec![press(key), Event::Text(" ".into())]);
                assert!(scene.card.as_ref().is_some_and(Card::is_closed), "{what}: {key:?} didn't close the card");
                assert_eq!(scene.heard, [], "{what}: {key:?} also reached the app");
            }
        }
    }

    #[test]
    fn tab_and_the_arrows_walk_the_card() {
        for card_first in [true, false] {
            let mut scene = Scene::with(Card::offer(), card_first);
            // The X, What's new, UPDATE AND RESTART.
            for _ in 0..3 {
                scene.frame(tap(Key::Tab));
            }
            scene.frame(tap(Key::Enter));
            assert!(matches!(scene.card, Some(Card::Offer(_, StartupPromptResponse::UpdateAndRestart))), "Tab, drawn first: {card_first}");

            let mut scene = Scene::with(Card::offer(), card_first);
            for _ in 0..3 {
                scene.frame(tap(Key::Tab));
            }
            // LATER is at the left of UPDATE AND RESTART. The arrow lands at the end of its pass.
            scene.frame(tap(Key::ArrowLeft));
            scene.frame(tap(Key::Enter));
            assert!(matches!(scene.card, Some(Card::Offer(_, StartupPromptResponse::Later))), "arrows, drawn first: {card_first}");
        }
    }

    /// Enter and Space that were down before the card came up press nothing in it, however long they
    /// are held; pressed again, they do.
    #[test]
    fn a_key_held_since_before_the_card_answers_nothing() {
        for key in [Key::Enter, Key::Space, Key::Escape] {
            for card in [Card::offer, Card::result] {
                let mut scene = Scene::new(false);
                scene.takes = false;
                scene.frame(vec![press(key)]);
                scene.card = Some(card());
                scene.frame(vec![press(key)]);
                scene.frame(vec![press(key)]);
                if key != Key::Escape {
                    scene.frame(vec![press(Key::Tab), press(key)]);
                }
                for _ in 0..3 {
                    scene.frame(vec![press(key)]);
                    assert!(scene.up(), "{key:?} held since before the card answered it");
                }
                scene.frame(vec![event(key, false)]);
                if key != Key::Escape {
                    assert!(scene.ctx.memory(|m| m.focused()).is_some(), "nothing in the card has the focus");
                }
                scene.frame(vec![press(key)]);
                assert!(!scene.up(), "{key:?} pressed again didn't answer the card");
            }
        }
    }

    /// The card's first pass is drawn over keys that were pressed before anyone could see it.
    #[test]
    fn a_key_pressed_in_the_pass_that_brings_the_card_answers_nothing() {
        for key in [Key::Enter, Key::Space, Key::Escape] {
            for card_first in [true, false] {
                let mut scene = Scene::new(card_first);
                scene.takes = false;
                scene.card = Some(Card::offer());
                scene.frame(vec![press(Key::Tab), press(key)]);
                assert!(scene.up(), "{key:?}, drawn first: {card_first}");
                // A card that comes back has its size already, and works from its first pass.
                scene.frame(vec![event(Key::Tab, false), event(key, false)]);
                scene.frame(Vec::new());
                scene.card = None;
                scene.frame(Vec::new());
                scene.frame(Vec::new());
                scene.card = Some(Card::offer());
                scene.frame(vec![press(Key::Tab), press(key)]);
                assert!(scene.up(), "{key:?} on a card that came back, drawn first: {card_first}");
            }
        }
    }

    /// Held a little too long, the key that closed the card doesn't go on to the app. Any other key,
    /// or the same one pressed again, is the app's.
    #[test]
    fn the_key_that_closed_the_card_stays_with_it_until_it_goes_up() {
        for (what, mut scene) in scenes() {
            scene.frame(tap(Key::Tab));
            scene.heard.clear();
            scene.frame(vec![press(Key::Space), Event::Text(" ".into())]);
            assert!(!scene.up(), "{what}");
            for _ in 0..3 {
                scene.frame(vec![press(Key::Space), Event::Text(" ".into())]);
            }
            assert_eq!(scene.heard, [], "{what}: a repeat reached the app");
            scene.frame(vec![Event::Text("b".into())]);
            scene.frame(vec![event(Key::Space, false), press(Key::Space), Event::Text(" ".into())]);
            assert_eq!(
                scene.heard,
                [Event::Text("b".into()), event(Key::Space, false), press(Key::Space), Event::Text(" ".into())],
                "{what}: the app has its keyboard back"
            );
            assert_eq!(scene.text, "b ", "{what}");
        }
    }

    /// A modifier that went down under the card and is still held writes nothing: the text after its
    /// repeat is another key's, one egui has no name for.
    #[test]
    fn a_held_modifier_takes_no_letter_with_it() {
        for held in [Key::ShiftLeft, Key::AltRight, Key::Escape] {
            let mut scene = Scene::with(Card::offer(), false);
            scene.frame(vec![press(held)]);
            scene.card = None;
            scene.frame(Vec::new());
            scene.frame(Vec::new());
            scene.heard.clear();
            scene.frame(vec![press(held), Event::Text("Ç".into())]);
            assert_eq!(scene.heard, [Event::Text("Ç".into())], "{held:?}");
        }
    }

    /// The app takes the card down by itself (`dismiss_offer`): the pass right after still belongs to
    /// it, since that is when egui learns the modal is gone, and the next one is the app's.
    #[test]
    fn the_app_has_its_keyboard_back_a_pass_after_it_takes_the_card_down() {
        for card_first in [true, false] {
            let mut scene = Scene::with(Card::offer(), card_first);
            scene.card = None;
            scene.frame(vec![press(Key::A), Event::Text("a".into())]);
            assert_eq!(scene.heard, [], "drawn first: {card_first}");
            let typed = [event(Key::A, false), press(Key::B), Event::Text("b".into())];
            scene.frame(typed.to_vec());
            assert_eq!(scene.heard, typed, "drawn first: {card_first}");
        }
    }

    /// egui runs a pass again when asked to, without the events: the card gets its key in the first, and
    /// the app hears nothing in either.
    #[test]
    fn a_discarded_pass_gives_no_key_away() {
        for card_first in [true, false] {
            let ctx = Context::default();
            let (mut offer, mut heard, mut answers, mut passes) = (prompt(), Vec::new(), Vec::new(), 0);
            let mut frame = |events: Vec<Event>| {
                let mut output = ctx.run_ui(RawInput { events, ..RawInput::default() }, |ui| {
                    passes += 1;
                    ui.ctx().request_discard("a test");
                    for card in [card_first, !card_first] {
                        if card {
                            answers.push(offer.show(ui.ctx()));
                        } else {
                            heard.extend(ui.input(|i| i.events.clone()));
                        }
                    }
                });
                output.textures_delta.clear();
            };
            for _ in 0..3 {
                frame(Vec::new());
            }
            frame(vec![press(Key::Escape), Event::Text("a".into())]);
            assert_eq!(passes, 8, "every frame ran twice");
            assert_eq!(heard, [], "drawn first: {card_first}");
            // An offer that was answered says so again if it is drawn again.
            let (before, after) = answers.split_at(6);
            assert!(before.iter().all(|a| *a == StartupPromptResponse::Pending), "drawn first: {card_first}: {before:?}");
            assert_eq!(after, [StartupPromptResponse::Later; 2], "drawn first: {card_first}");
        }
    }

    /// A modal of the app's own above the card has the keyboard.
    #[test]
    fn a_modal_above_the_card_has_the_keyboard() {
        let ctx = Context::default();
        let (mut offer, mut text) = (prompt(), String::new());
        let mut frame = |events: Vec<Event>, modal: bool| {
            let mut output = ctx.run_ui(RawInput { events, ..RawInput::default() }, |ui| {
                assert_eq!(offer.show(ui.ctx()), StartupPromptResponse::Pending);
                if modal {
                    egui::Modal::new(Id::unique("the app's")).show(ui.ctx(), |ui| ui.text_edit_singleline(&mut text).request_focus());
                }
            });
            output.textures_delta.clear();
        };
        for (events, modal) in [(vec![], false), (vec![], false), (vec![], true), (vec![], true), (vec![Event::Text("name".into())], true)] {
            frame(events, modal);
        }
        frame(tap(Key::Enter), true);
        assert_eq!(text, "name");
    }

    /// The error of a failed check can be selected and copied, by the card and not by the app.
    #[test]
    fn the_error_on_the_card_can_be_copied() {
        for card_first in [true, false] {
            let mut scene = Scene::with(Card::result(), card_first);
            let output = scene.frame(Vec::new());
            let error = output.shapes.iter().find_map(|s| text_rect(&s.shape, "no network")).expect("the error is painted");
            let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            let (from, to) = (error.left_center() + vec2(1.0, 0.0), error.right_center() + vec2(3.0, 0.0));
            scene.frame(vec![Event::PointerMoved(from)]);
            scene.frame(vec![button(from, true)]);
            scene.frame(vec![Event::PointerMoved(to)]);
            scene.frame(vec![button(to, false)]);
            scene.frame(vec![Event::Copy]);
            assert_eq!(scene.copied, ["no network"], "drawn first: {card_first}");
            assert_eq!(scene.heard, [], "drawn first: {card_first}");
        }
    }

    fn text_rect(shape: &egui::Shape, text: &str) -> Option<Rect> {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|s| text_rect(s, text)),
            egui::Shape::Text(t) if t.galley.text() == text => Some(t.galley.rect.translate(t.pos.to_vec2())),
            _ => None,
        }
    }

    /// A screen reader presses the card's buttons without any key.
    #[test]
    fn a_screen_reader_still_presses_the_buttons() {
        use egui_kittest::kittest::Queryable as _;
        let mut harness = egui_kittest::Harness::builder().allow_missing_glyphs().build_ui_state(
            |ui, card: &mut Card| {
                ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
                card.show(ui.ctx());
            },
            Card::offer(),
        );
        harness.run_steps(2);
        harness.get_by_label("UPDATE AND RESTART").click_accesskit();
        harness.run_steps(2);
        assert!(matches!(harness.state(), Card::Offer(_, StartupPromptResponse::UpdateAndRestart)));
    }

    /// One pass of a window of an app with two. The main one declares the other, or egui forgets it.
    fn window_frame(ctx: &Context, id: ViewportId, events: Vec<Event>, mut ui: impl FnMut(&Context)) -> egui::FullOutput {
        let other = second_window();
        let viewports = [(ViewportId::ROOT, ViewportInfo::default()), (other, ViewportInfo::default())].into_iter().collect();
        let mut output = ctx.run_ui(RawInput { viewport_id: id, viewports, events, ..RawInput::default() }, |root| {
            if id == ViewportId::ROOT {
                root.ctx().show_viewport_deferred(other, egui::ViewportBuilder::default(), |_, _| {});
            }
            ui(root.ctx());
        });
        output.textures_delta.clear();
        output
    }

    fn second_window() -> ViewportId {
        ViewportId::from_hash_of("the second window")
    }

    /// Only the window with the card is held back: the other keeps its keyboard as it keeps its mouse,
    /// whichever of them has the card.
    #[test]
    fn a_card_holds_the_keyboard_of_its_own_window() {
        for (with_card, free) in [(ViewportId::ROOT, second_window()), (second_window(), ViewportId::ROOT)] {
            let ctx = Context::default();
            ctx.set_embed_viewports(false);
            let mut card = Card::offer();
            let mut heard = Vec::new();
            for _ in 0..3 {
                window_frame(&ctx, ViewportId::ROOT, Vec::new(), |ctx| {
                    if with_card == ViewportId::ROOT {
                        card.show(ctx)
                    }
                });
                window_frame(&ctx, second_window(), Vec::new(), |ctx| {
                    if with_card != ViewportId::ROOT {
                        card.show(ctx)
                    }
                });
            }
            let typed = vec![press(Key::Escape), Event::Text("a".into())];
            window_frame(&ctx, free, typed.clone(), |ctx| heard.extend(ctx.input(|i| i.events.clone())));
            assert_eq!(heard, typed, "the window without the card lost its keyboard");
            assert!(card.is_up(), "a key of the other window answered the card");
            heard.clear();
            window_frame(&ctx, with_card, typed, |ctx| {
                heard.extend(ctx.input(|i| i.events.clone()));
                card.show(ctx);
            });
            assert_eq!(heard, [], "the window with the card got its keyboard");
            assert!(card.is_closed());
        }
    }

    /// The same for a window drawn in the middle of its parent's pass, which has the card or not.
    #[test]
    fn a_card_holds_the_keyboard_of_its_own_immediate_window() {
        for card_in_child in [true, false] {
            let ctx = Context::default();
            ctx.set_embed_viewports(false);
            let typed = vec![press(Key::Escape), Event::Text("a".into())];
            let for_child = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            let events = std::rc::Rc::clone(&for_child);
            Context::set_immediate_viewport_renderer(move |ctx, mut window| {
                let viewports = [(ViewportId::ROOT, ViewportInfo::default()), (window.ids.this, ViewportInfo::default())].into_iter().collect();
                let input = RawInput { viewport_id: window.ids.this, viewports, events: events.take(), ..RawInput::default() };
                ctx.run_ui(input, |ui| (window.viewport_ui_cb)(ui)).textures_delta.clear();
            });
            let mut card = Card::offer();
            let (mut parent, mut child) = (Vec::new(), Vec::new());
            let mut frame = |to_parent: Vec<Event>, to_child: Vec<Event>| {
                for_child.replace(to_child);
                let viewports = [(ViewportId::ROOT, ViewportInfo::default()), (second_window(), ViewportInfo::default())].into_iter().collect();
                let mut output = ctx.run_ui(RawInput { viewports, events: to_parent, ..RawInput::default() }, |ui| {
                    ui.ctx().show_viewport_immediate(second_window(), egui::ViewportBuilder::default(), |ui, _| {
                        child.extend(ui.input(|i| i.events.clone()));
                        if card_in_child {
                            card.show(ui.ctx());
                        }
                    });
                    // After the child's pass: the parent's input is its own again.
                    parent.extend(ui.input(|i| i.events.clone()));
                    if !card_in_child {
                        card.show(ui.ctx());
                    }
                });
                output.textures_delta.clear();
                (std::mem::take(&mut parent), std::mem::take(&mut child), card.is_closed())
            };
            for _ in 0..3 {
                frame(Vec::new(), Vec::new());
            }
            let (to_free, to_card) = if card_in_child {
                ((typed.clone(), Vec::new()), (Vec::new(), typed.clone()))
            } else {
                ((Vec::new(), typed.clone()), (typed.clone(), Vec::new()))
            };
            let (parent, child, closed) = frame(to_free.0.clone(), to_free.1.clone());
            assert_eq!((parent, child, closed), (to_free.0, to_free.1, false), "the free window, card in the child: {card_in_child}");
            assert_eq!(frame(to_card.0, to_card.1), (Vec::new(), Vec::new(), true), "the window with the card, in the child: {card_in_child}");
        }
    }

    /// What counts as being busy, in any window: and that a window that closes with a button down
    /// doesn't hold the cards back for ever.
    #[test]
    fn the_pause_counts_every_window() {
        let ctx = Context::default();
        ctx.set_embed_viewports(false);
        install(&ctx);
        let second = |events| window_frame(&ctx, second_window(), events, |_| {});
        let main = |events| window_frame(&ctx, ViewportId::ROOT, events, |_| {});
        let button = |pressed| Event::PointerButton { pos: pos2(5.0, 5.0), button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        let preedit = |text: &str| Event::Ime(ImeEvent::Preedit { text: text.into(), active_range_chars: None });
        main(vec![Event::PointerMoved(pos2(5.0, 5.0))]);
        assert_eq!(wait_for_pause(&ctx), None, "moving the pointer is no use of the app");
        for used in [Event::Text("a".into()), press(Key::A), event(Key::A, false), Event::Paste("a".into()), Event::Copy] {
            second(vec![used.clone()]);
            assert!(wait_for_pause(&ctx).is_some_and(|wait| wait <= PAUSE), "{used:?} in the other window");
            main(Vec::new());
            assert!(wait_for_pause(&ctx).is_some(), "{used:?}: forgotten by the next pass");
            rest(&ctx, PAUSE);
            assert_eq!(wait_for_pause(&ctx), None, "{used:?}");
        }
        for (begins, ends) in [(button(true), button(false)), (preedit("ni"), preedit(""))] {
            second(vec![begins.clone()]);
            rest(&ctx, PAUSE * 10);
            assert_eq!(wait_for_pause(&ctx), Some(PAUSE), "{begins:?} is still going on");
            second(vec![ends.clone()]);
            assert!(wait_for_pause(&ctx).is_some(), "the pause begins with {ends:?}");
            rest(&ctx, PAUSE);
            assert_eq!(wait_for_pause(&ctx), None, "{ends:?}");
        }
        // A button whose release got lost holds nothing back for ever; one that drags does.
        second(vec![button(true)]);
        rest(&ctx, HELD);
        assert_eq!(wait_for_pause(&ctx), None, "a button nobody has heard of for {HELD:?}");
        second(vec![Event::PointerMoved(pos2(9.0, 9.0))]);
        assert_eq!(wait_for_pause(&ctx), Some(PAUSE), "it was a long drag");
        rest(&ctx, PAUSE);
        ctx.run_ui(RawInput::default(), |_| {}).textures_delta.clear();
        assert_eq!(wait_for_pause(&ctx), None, "the window that closed is still pressed");
    }
}
