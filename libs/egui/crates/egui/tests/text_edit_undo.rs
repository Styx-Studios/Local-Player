//! The undo history of a [`TextEdit`] belongs to the text the widget edited: when the application
//! puts another text behind the same id, `Ctrl+Z` must not bring the old one into it.

use egui::text::{CCursor, CCursorRange};
use egui::{
    CompletionPopup, Context, DragValue, Event, Id, Key, Modifiers, PointerButton, Pos2, RawInput,
    Rect, Sense, Suggestion, TextEdit, Ui, ViewportBuilder, ViewportId, pos2,
    text_edit::TextEditState, vec2,
};

/// One text field whose text, focus and presence the test controls, two seconds apart per frame
/// (long enough for a text that did not change to become an undo point).
struct Field {
    ctx: Context,
    id: Id,
    viewport: ViewportId,
    text: String,
    password: bool,
    focus: bool,
    time: f64,
    /// Seconds per frame.
    step: f64,
}

impl Field {
    fn new(text: &str) -> Self {
        Self {
            ctx: Context::default(),
            id: Id::unique("undo-field"),
            viewport: ViewportId::ROOT,
            text: text.to_owned(),
            password: false,
            focus: true,
            time: 0.0,
            step: 2.0,
        }
    }

    /// A frame whose content is `run_ui`, which may run more than once.
    fn run(&mut self, events: Vec<Event>, mut run_ui: impl FnMut(&mut Self, &mut Ui)) {
        self.time += self.step;
        let ctx = self.ctx.clone();
        let input = RawInput {
            viewport_id: self.viewport,
            viewports: core::iter::once((self.viewport, Default::default())).collect(),
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 300.0))),
            time: Some(self.time),
            events,
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| run_ui(self, ui));
        output.textures_delta.clear();
    }

    fn show(&mut self, ui: &mut Ui) {
        let id = self.id;
        if self.focus {
            ui.memory_mut(|mem| mem.request_focus(id));
        } else {
            ui.memory_mut(|mem| mem.surrender_focus(id));
        }
        self.show_as_is(ui);
    }

    /// Shows the field without touching the focus.
    fn show_as_is(&mut self, ui: &mut Ui) {
        let edit = TextEdit::singleline(&mut self.text)
            .id(self.id)
            .password(self.password)
            .cursor_at_end(true);
        ui.add(edit);
    }

    fn frame(&mut self, events: Vec<Event>) -> &str {
        self.run(events, |field, ui| field.show(ui));
        &self.text
    }

    /// Types `typed` in the focused field and waits until it is an undo point.
    fn type_text(&mut self, typed: &str) {
        self.focus = true;
        self.frame(vec![]);
        self.frame(vec![Event::Text(typed.to_owned())]);
        self.frame(vec![]);
    }

    /// Erases the whole text, as the person would.
    fn erase(&mut self) {
        self.frame(vec![
            key(Key::A, Modifiers::COMMAND),
            key(Key::Backspace, Modifiers::NONE),
        ]);
    }

    /// Leaves the field and shows it without the focus.
    fn leave(&mut self) {
        self.focus = false;
        self.frame(vec![]);
    }

    fn undo(&mut self) -> &str {
        self.focus = true;
        self.frame(vec![undo()])
    }

    fn redo(&mut self) -> &str {
        self.focus = true;
        self.frame(vec![key(Key::Y, Modifiers::COMMAND)])
    }

    /// The application edits the text and declares it.
    fn insert(&mut self, after: &str) {
        let before = core::mem::replace(&mut self.text, after.to_owned());
        TextEditState::record_edit(&self.ctx, self.id, &before, after);
        if let Some(mut state) = TextEditState::load(&self.ctx, self.id) {
            let end = CCursor::new(after.chars().count());
            state.cursor.set_char_range(Some(CCursorRange::one(end)));
            state.store(&self.ctx, self.id);
        }
    }

    /// Is there nothing in the history, neither the first point nor a change not yet a point?
    fn history_is_empty(&self) -> bool {
        let undoer = TextEditState::load(&self.ctx, self.id)
            .expect("the field stored its state")
            .undoer();
        !undoer.is_in_flux() && format!("{undoer:?}") == "Undoer { undo count: 0, redo count: 0 }"
    }
}

fn key(key: Key, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    }
}

fn button(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    }
}

fn undo() -> Event {
    key(Key::Z, Modifiers::COMMAND)
}

fn set_value(id: Id, value: &str) -> Event {
    Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
        action: egui::accesskit::Action::SetValue,
        target_node: id.accesskit_id(),
        target_tree: egui::accesskit::TreeId::ROOT,
        data: Some(egui::accesskit::ActionData::Value(value.into())),
    })
}

#[test]
fn a_text_switched_without_the_focus_leaves_nothing_to_undo_or_redo() {
    let mut field = Field::new("note A");
    field.type_text(" typed");
    assert_eq!(field.undo(), "note A", "undo works while the text stays");
    assert_eq!(field.redo(), "note A typed");
    field.undo();
    field.leave();

    field.text = "note B".to_owned();
    assert_eq!(field.redo(), "note B");
    field.leave();
    field.text = "note C".to_owned();
    field.frame(vec![]);
    field.focus = true;
    field.frame(vec![]);
    assert_eq!(field.undo(), "note C");
    assert_eq!(field.undo(), "note C");
    assert_eq!(field.redo(), "note C");
}

#[test]
fn undo_in_the_frame_the_focus_arrives_finds_nothing_of_another_text() {
    let mut field = Field::new("note A");
    field.type_text(" typed");
    field.leave();
    field.text = "note B".to_owned();
    assert_eq!(field.undo(), "note B");
}

#[test]
fn a_text_switched_while_the_field_was_not_shown_leaves_nothing_to_undo() {
    let mut field = Field::new("note A");
    field.type_text(" typed");
    field.run(vec![], |_, _| {});
    field.text = "note B".to_owned();
    assert_eq!(field.undo(), "note B");
}

#[test]
fn a_text_switched_in_a_pass_without_the_field_leaves_nothing_to_undo_even_with_the_focus_kept() {
    let mut field = Field::new("note A");
    field.type_text(" typed");
    field.run(vec![], |field, ui| {
        // Another widget under the same id keeps the focus, as the button of a `DragValue` does.
        ui.interact(
            Rect::from_min_size(Pos2::ZERO, vec2(10.0, 10.0)),
            field.id,
            Sense::click(),
        );
    });
    assert!(field.ctx.memory(|mem| mem.has_focus(field.id)));
    field.text = "note B".to_owned();
    field.run(vec![undo()], |field, ui| {
        assert!(ui.memory(|mem| mem.has_focus(field.id)));
        field.show_as_is(ui);
    });
    assert_eq!(field.text, "note B");
}

/// `Enter` gives the focus up inside the field; the application moves on to the next item and
/// asks for the focus again before the pass ends, so the field is never shown without it.
#[test]
fn a_text_switched_on_enter_with_the_focus_asked_again_leaves_nothing_to_undo() {
    let mut field = Field::new("cell A1");
    field.type_text(" typed");
    field.run(vec![key(Key::Enter, Modifiers::NONE)], |field, ui| {
        field.show_as_is(ui);
        assert!(!ui.memory(|mem| mem.has_focus(field.id)));
        field.text = "cell A2".to_owned();
        ui.memory_mut(|mem| mem.request_focus(field.id));
    });
    assert_eq!(field.undo(), "cell A2");
}

/// The focus given up after the field was shown, and asked again before it is shown next.
#[test]
fn a_text_switched_between_two_passes_with_the_focus_moving_leaves_nothing_to_undo() {
    let mut field = Field::new("note A");
    field.type_text(" typed");
    field.run(vec![], |field, ui| {
        field.show_as_is(ui);
        ui.memory_mut(|mem| mem.surrender_focus(field.id));
    });
    field.text = "note B".to_owned();
    assert_eq!(field.undo(), "note B");
}

/// A list drawn before the field switches the item on the click that takes the focus from the field:
/// the field still handles that pass's events with the focus, over the new text.
#[test]
fn a_text_switched_by_the_click_that_takes_the_focus_leaves_nothing_to_undo() {
    let mut field = Field::new("note A");
    field.type_text(" typed");
    let away = pos2(390.0, 290.0);
    field.run(
        vec![Event::PointerMoved(away), button(away, true)],
        |field, ui| field.show_as_is(ui),
    );
    field.time -= 1.9; // A click is quick.
    field.run(vec![button(away, false)], |field, ui| {
        assert!(ui.memory(|mem| mem.has_focus(field.id)));
        if ui.input(|i| i.pointer.any_click()) {
            field.text = "note B".to_owned();
        }
        field.show_as_is(ui);
        assert!(!ui.memory(|mem| mem.has_focus(field.id)));
    });
    assert_eq!(field.text, "note B");
    assert_eq!(field.undo(), "note B");
}

/// The same, with the focus gone (or the field no longer shown) only in the next pass.
#[test]
fn a_text_switched_in_the_last_pass_with_the_focus_leaves_nothing_to_undo() {
    for shown_without_the_focus in [true, false] {
        let mut field = Field::new("note A");
        field.type_text(" typed");
        field.text = "note B".to_owned();
        field.frame(vec![]);
        if shown_without_the_focus {
            field.leave();
        } else {
            field.run(vec![], |_, _| {});
        }
        assert_eq!(field.undo(), "note B", "{shown_without_the_focus}");
    }
}

/// When a list switches its item.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Pick {
    Press,
    DragStart,
    Drop,
}

/// A list can switch the item before the click that takes the focus from the field, or in a drag or
/// a long press, which take it from nobody. The field is then shown with the focus over the new text.
#[test]
fn a_text_switched_during_a_press_elsewhere_leaves_nothing_to_undo() {
    for pick in [Pick::Press, Pick::DragStart, Pick::Drop] {
        for list_first in [true, false] {
            for held in 1..=4 {
                for step in [0.05, 2.0] {
                    let case = format!("{pick:?} list_first={list_first} held={held} step={step}");
                    let mut field = Field::new("note A");
                    field.type_text(" typed");
                    field.step = step;
                    let show = |field: &mut Field, ui: &mut Ui| {
                        let list = |field: &mut Field, ui: &mut Ui| {
                            let rect = Rect::from_min_size(pos2(200.0, 200.0), vec2(100.0, 50.0));
                            let sense = Sense::click_and_drag();
                            let item = ui.interact(rect, Id::unique("item"), sense);
                            let picked = match pick {
                                Pick::Press => {
                                    item.hovered() && ui.input(|i| i.pointer.any_pressed())
                                }
                                Pick::DragStart => item.drag_started(),
                                Pick::Drop => item.drag_stopped(),
                            };
                            if picked {
                                field.text = "note B".to_owned();
                            }
                        };
                        if list_first {
                            list(field, ui);
                        }
                        field.show_as_is(ui);
                        if !list_first {
                            list(field, ui);
                        }
                    };
                    let mut pos = pos2(210.0, 210.0);
                    field.run(vec![Event::PointerMoved(pos)], show);
                    field.run(vec![button(pos, true)], show);
                    for _ in 0..held {
                        if pick != Pick::Press {
                            pos.x += 15.0;
                        }
                        field.run(vec![Event::PointerMoved(pos)], show);
                    }
                    field.run(vec![button(pos, false)], show);
                    field.run(vec![], show);
                    field.run(vec![], show);
                    assert_eq!(field.text, "note B", "{case}");
                    field.leave();
                    assert_eq!(field.undo(), "note B", "{case}");
                }
            }
        }
    }
}

/// Selecting with the mouse is a press too, but in the field: what the application completes or
/// formats meanwhile is the same text.
#[test]
fn a_change_by_the_application_during_a_press_in_the_field_keeps_the_history() {
    for held in 1..=4 {
        for step in [0.05, 2.0] {
            let mut field = Field::new("");
            field.type_text("1234");
            field.step = step;
            let show = |field: &mut Field, ui: &mut Ui| field.show_as_is(ui);
            let mut pos = pos2(12.0, 14.0);
            field.run(vec![Event::PointerMoved(pos)], show);
            field.run(vec![button(pos, true)], show);
            field.text = "12:34".to_owned();
            for _ in 0..held {
                pos.x += 10.0;
                field.run(vec![Event::PointerMoved(pos)], show);
            }
            field.text = "12:34:00".to_owned();
            field.run(vec![button(pos, false)], show);
            field.run(vec![], show);
            assert!(field.ctx.memory(|mem| mem.has_focus(field.id)));
            field.step = 2.0;
            field.leave();
            let mut texts = vec![];
            for _ in 0..12 {
                texts.push(field.undo().to_owned());
            }
            assert!(
                texts.contains(&"1234".to_owned()),
                "{held} {step} {texts:?}"
            );
        }
    }
}

#[test]
fn an_edit_recorded_by_the_application_is_one_undo_step() {
    let mut field = Field::new("=");
    field.type_text("SUM(");
    field.leave();
    field.insert("=SUM(A1");
    // Typed in the very frame the focus is back.
    field.focus = true;
    field.step = 0.05;
    assert_eq!(field.frame(vec![Event::Text(":".to_owned())]), "=SUM(A1:");
    assert_eq!(field.frame(vec![Event::Text("B".to_owned())]), "=SUM(A1:B");
    assert_eq!(
        field.undo(),
        "=SUM(A1",
        "what is typed is not a step per key"
    );
    assert_eq!(field.undo(), "=SUM(");
    assert_eq!(field.undo(), "=");
    assert_eq!(field.undo(), "=");
    assert_eq!(field.redo(), "=SUM(");
    assert_eq!(field.redo(), "=SUM(A1");

    // A new edit drops what was undone, here and with the focus kept.
    field.undo();
    field.leave();
    field.insert("=SUM(B2");
    assert_eq!(field.redo(), "=SUM(B2");
    field.insert("=SUM(B2:B3");
    assert_eq!(field.undo(), "=SUM(B2");
    assert_eq!(field.undo(), "=SUM(");
}

#[test]
fn an_edit_recorded_with_the_cursor_already_after_it_can_be_undone_past_it() {
    let mut field = Field::new("draft");
    field.type_text("!");
    field.leave();
    let mut state = TextEditState::load(&field.ctx, field.id).expect("stored");
    state
        .cursor
        .set_char_range(Some(CCursorRange::one(CCursor::new(15))));
    state.store(&field.ctx, field.id);
    field.insert("draft! inserted");
    let mut texts = vec![];
    for _ in 0..4 {
        texts.push(field.undo().to_owned());
    }
    assert_eq!(texts.last().map(String::as_str), Some("draft"), "{texts:?}");
}

/// The field was shown but never had the focus: it has no cursor yet, and starts at the end.
#[test]
fn an_edit_recorded_before_the_first_focus_is_undone_at_once() {
    let mut field = Field::new("draft");
    field.leave();
    field.text = "draft inserted".to_owned();
    TextEditState::record_edit(&field.ctx, field.id, "draft", "draft inserted");
    assert_eq!(field.undo(), "draft");
}

/// The application replaces the whole text by a shorter one and does not touch the cursor.
#[test]
fn a_recorded_edit_shorter_than_the_cursor_can_be_undone() {
    // The third has more bytes, but fewer chars, than the cursor is into the old text.
    for after in ["a", "", "áéíóúã", "日本"] {
        for select in [false, true] {
            for with_focus in [false, true] {
                let mut field = Field::new("");
                field.type_text("abcdefghijkl");
                if select {
                    let shift_left = key(Key::ArrowLeft, Modifiers::SHIFT);
                    field.frame(vec![shift_left; 11]);
                }
                if !with_focus {
                    field.leave();
                }
                field.text = after.to_owned();
                TextEditState::record_edit(&field.ctx, field.id, "abcdefghijkl", after);
                let case = format!("{after:?} select={select} with_focus={with_focus}");
                assert_eq!(field.undo(), "abcdefghijkl", "{case}");
                let mut texts = vec![];
                for _ in 0..3 {
                    texts.push(field.undo().to_owned());
                }
                assert!(texts.contains(&String::new()), "{case} {texts:?}");
            }
        }
    }
}

/// A drag elsewhere that writes in the field, as pointing at cells does in a formula: every change
/// has to be recorded, or none of them counts.
#[test]
fn a_drag_elsewhere_keeps_the_history_only_if_every_change_is_recorded() {
    let changes = ["=A1", "=A1:A2", "=A1:A3"];
    for unrecorded in [None, Some(0), Some(1), Some(2)] {
        for change_first in [true, false] {
            let mut field = Field::new("");
            field.type_text("=");
            field.step = 0.05;
            let mut pos = pos2(210.0, 210.0);
            let show = |field: &mut Field, ui: &mut Ui| field.show_as_is(ui);
            field.run(vec![Event::PointerMoved(pos)], show);
            field.run(vec![button(pos, true)], show);
            for (i, change) in changes.into_iter().enumerate() {
                pos.x += 15.0;
                field.run(vec![Event::PointerMoved(pos)], |field, ui| {
                    if !change_first {
                        field.show_as_is(ui);
                    }
                    if unrecorded == Some(i) {
                        field.text = change.to_owned();
                    } else {
                        field.insert(change);
                    }
                    if change_first {
                        field.show_as_is(ui);
                    }
                });
            }
            field.run(vec![button(pos, false)], show);
            field.run(vec![], show);
            field.step = 2.0;
            field.leave();

            let case = format!("unrecorded={unrecorded:?} change_first={change_first}");
            if unrecorded.is_none() {
                for text in ["=A1:A2", "=A1", "=", ""] {
                    assert_eq!(field.undo(), text, "{case}");
                }
            } else {
                assert_eq!(field.undo(), "=A1:A3", "{case}");
            }
        }
    }
}

/// The button is drawn before the field: the text changes, declared, in the pass the click takes the
/// focus from it.
#[test]
fn an_edit_recorded_by_the_click_that_takes_the_focus_keeps_the_history() {
    let mut field = Field::new("draft");
    field.type_text("!");
    let away = pos2(390.0, 290.0);
    let show = |field: &mut Field, ui: &mut Ui| {
        if ui.input(|i| i.pointer.any_click()) {
            field.insert("draft! inserted");
        }
        field.show_as_is(ui);
    };
    field.step = 0.05;
    field.run(vec![Event::PointerMoved(away), button(away, true)], show);
    field.run(vec![button(away, false)], show);
    assert!(!field.ctx.memory(|mem| mem.has_focus(field.id)));
    assert_eq!(field.undo(), "draft!");
    assert_eq!(field.undo(), "draft");
}

#[test]
fn a_recorded_edit_does_not_let_another_text_in() {
    // The item was switched before the insertion: only the insertion can be undone.
    let mut field = Field::new("note A");
    field.type_text(" typed");
    field.leave();
    field.text = "note B".to_owned();
    field.insert("note B inserted");
    for _ in 0..6 {
        assert_eq!(field.undo(), "note B");
    }

    // It is switched after it, and the field was not shown in between.
    field.leave();
    field.insert("note B again");
    field.text = "note C".to_owned();
    assert_eq!(field.undo(), "note C");

    // It counts once: a later change is judged as any other.
    field.leave();
    field.insert("note C inserted");
    field.focus = true;
    field.frame(vec![]);
    field.leave();
    field.text = "note D".to_owned();
    assert_eq!(field.undo(), "note D");
}

#[test]
fn a_recorded_edit_is_ignored_by_a_password_field_and_by_one_never_shown() {
    let mut field = Field::new("");
    field.password = true;
    field.type_text("hunter2");
    field.leave();
    field.insert("generated");
    assert!(field.history_is_empty());
    assert_eq!(field.undo(), "generated");

    let mut field = Field::new("never shown");
    field.insert("inserted");
    assert!(TextEditState::load(&field.ctx, field.id).is_none());
}

#[test]
fn a_recorded_edit_goes_on_from_a_history_the_application_set() {
    let mut field = Field::new("draft");
    field.type_text("!");
    field.leave();
    field.text = "rewritten".to_owned();
    let mut state = TextEditState::load(&field.ctx, field.id).expect("stored");
    state.set_undoer(state.undoer());
    state.store(&field.ctx, field.id);
    field.insert("rewritten twice");
    assert_eq!(field.undo(), "rewritten");
    assert_eq!(field.undo(), "draft!");
}

/// The click on a suggestion is a press outside of the field, and the focus stays in it.
#[test]
fn a_suggestion_accepted_with_a_click_keeps_the_history() {
    let mut field = Field::new("");
    let show = |field: &mut Field, ui: &mut Ui| {
        let id = field.id;
        if field.focus {
            ui.memory_mut(|mem| mem.request_focus(id));
        } else {
            ui.memory_mut(|mem| mem.surrender_focus(id));
        }
        ui.add_space(150.0);
        CompletionPopup::new(id).show(
            ui,
            TextEdit::singleline(&mut field.text).cursor_at_end(true),
            |query| match query.word {
                "/h" => vec![Suggestion::new("/help")],
                _ => vec![],
            },
        );
    };
    field.run(vec![], show);
    field.run(vec![Event::Text("/h".to_owned())], show);
    field.run(vec![], show);
    field.run(vec![], show);
    let popup = field.id.with("completion_popup");
    let rect = field.ctx.memory(|mem| mem.area_rect(popup));
    let pos = rect.expect("the popup is open").center();
    field.step = 0.05;
    field.run(vec![Event::PointerMoved(pos)], show);
    field.run(vec![button(pos, true)], show);
    field.run(vec![button(pos, false)], show);
    assert_eq!(field.text, "/help");
    field.step = 2.0;
    field.run(vec![], show);
    field.focus = false;
    field.run(vec![], show);
    field.focus = true;
    field.run(vec![undo()], show);
    assert_eq!(field.text, "/h");
}

#[test]
fn undo_after_a_switch_goes_back_to_the_new_text() {
    let mut field = Field::new("note A");
    field.type_text(" typed");
    field.leave();
    field.text = "note B".to_owned();
    // Typed in the very frame the focus arrives.
    field.focus = true;
    assert_eq!(field.frame(vec![Event::Text("!".to_owned())]), "note B!");
    assert_eq!(field.undo(), "note B");
    assert_eq!(field.undo(), "note B");
    assert_eq!(field.redo(), "note B!");
}

#[test]
fn the_same_text_keeps_its_history() {
    let mut field = Field::new("note A");
    field.type_text(" typed");
    field.leave();
    field.frame(vec![]);
    field.focus = true;
    field.frame(vec![]);
    field.run(vec![], |_, _| {});
    assert_eq!(field.undo(), "note A");
    field.leave();
    assert_eq!(field.text, "note A");
}

#[test]
fn a_change_by_the_application_keeps_the_history_while_the_focus_stays() {
    let mut field = Field::new("");
    field.type_text("1234");
    field.text = "12:34".to_owned();
    field.frame(vec![]);
    assert_eq!(field.frame(vec![]), "12:34");
    assert_eq!(field.undo(), "1234");
    assert_eq!(field.undo(), "");
    // Leaving after it, the text still is the one the field left.
    assert_eq!(field.redo(), "1234");
    field.text = "12:34".to_owned();
    field.frame(vec![]);
    field.frame(vec![]);
    field.leave();
    assert_eq!(field.undo(), "1234");
}

#[test]
fn clear_undoer_is_for_a_switch_with_the_focus_kept() {
    let mut field = Field::new("note A");
    field.type_text(" typed");
    field.text = "note B".to_owned();
    let mut state = TextEditState::load(&field.ctx, field.id).expect("stored");
    state.clear_undoer();
    state.store(&field.ctx, field.id);
    assert_eq!(field.undo(), "note B");
}

#[test]
fn a_discarded_pass_keeps_the_history() {
    let mut field = Field::new("note A");
    field.type_text(" typed");
    let discard_first = |field: &mut Field, events, change: Option<&str>| {
        let mut passes = 0;
        field.run(events, |field, ui| {
            field.show(ui);
            passes += 1;
            if passes == 1 {
                ui.ctx().request_discard("test");
                if let Some(change) = change {
                    field.text = change.to_owned();
                }
            }
        });
        assert_eq!(passes, 2);
    };
    discard_first(&mut field, vec![], None);
    // The application changes the text in the discarded pass, with the focus kept.
    discard_first(&mut field, vec![], Some("note A TYPED"));
    field.frame(vec![]);
    assert_eq!(field.undo(), "note A typed");
    assert_eq!(field.undo(), "note A");

    // The focus arrives in a pass that is discarded: once is enough for the other text's history,
    // and what is typed in it can be undone in the next.
    field.leave();
    field.text = "note B".to_owned();
    field.focus = true;
    discard_first(&mut field, vec![Event::Text("!".to_owned())], None);
    assert_eq!(field.text, "note B!");
    assert_eq!(field.undo(), "note B");
}

#[test]
fn a_password_field_drops_its_history_when_it_loses_the_focus() {
    let mut field = Field::new("");
    field.password = true;
    field.type_text("hunter2");
    assert_eq!(field.undo(), "", "undo works while the focus stays");
    assert_eq!(field.redo(), "hunter2");
    assert!(!field.history_is_empty());

    field.leave();
    assert!(field.history_is_empty());
    assert_eq!(field.undo(), "hunter2", "even with the same text");

    // In the same pass, when the field itself gives the focus up.
    field.frame(vec![Event::Text("!".to_owned())]);
    assert!(!field.history_is_empty());
    field.run(vec![key(Key::Enter, Modifiers::NONE)], |field, ui| {
        field.show_as_is(ui);
    });
    assert!(field.history_is_empty());

    // Typed just before leaving.
    field.focus = true;
    field.frame(vec![]);
    field.frame(vec![Event::Text("?".to_owned())]);
    field.leave();
    assert!(field.history_is_empty());

    // Emptied by the application, as a lock screen does.
    field.text.clear();
    assert_eq!(field.undo(), "");
}

#[test]
fn a_password_field_that_vanished_with_the_focus_comes_back_without_history() {
    let mut field = Field::new("");
    field.password = true;
    field.type_text("hunter2");
    field.erase();
    assert_eq!(field.text, "", "the field left the text empty itself");
    field.run(vec![], |_, _| {});
    assert_eq!(field.undo(), "");
}

#[test]
fn revealing_a_password_does_not_bring_its_history_back() {
    let mut field = Field::new("");
    field.password = true;
    field.type_text("hunter2");
    field.erase();
    assert_eq!(field.text, "");
    // The dialog closed with the focus in the field. It opens for another entry, whose password
    // is empty too, already revealed.
    field.run(vec![], |_, _| {});
    field.password = false;
    assert_eq!(field.undo(), "");

    // The other way around: typed revealed, and back hidden.
    field.type_text("abc");
    field.erase();
    field.run(vec![], |_, _| {});
    field.password = true;
    assert_eq!(field.undo(), "");
    field.password = false;
    field.leave();

    // Hidden and revealed again without the focus.
    field.type_text("abc");
    field.leave();
    field.password = true;
    field.frame(vec![]);
    assert!(field.history_is_empty());
    field.password = false;
    field.frame(vec![]);
    assert_eq!(field.undo(), "abc");
}

#[test]
fn a_password_revealed_with_the_focus_kept_can_still_be_undone_until_it_is_left() {
    let mut field = Field::new("");
    field.password = true;
    field.type_text("hunter2");
    field.password = false;
    field.frame(vec![]);
    assert_eq!(field.undo(), "");
    assert_eq!(field.redo(), "hunter2");
    field.leave();
    assert!(field.history_is_empty());
}

#[test]
fn a_value_set_by_a_screen_reader_without_the_focus_can_be_undone_in_its_own_text() {
    let mut field = Field::new("note A");
    field.type_text(" typed");
    field.leave();
    assert_eq!(field.frame(vec![set_value(field.id, "spoken")]), "spoken");
    assert_eq!(field.undo(), "note A typed");
    assert_eq!(field.undo(), "note A");

    field.leave();
    field.text = "note B".to_owned();
    assert_eq!(field.frame(vec![set_value(field.id, "spoken")]), "spoken");
    assert_eq!(field.undo(), "note B");
    assert_eq!(field.undo(), "note B");

    // In the frame the focus arrives, over another text.
    field.leave();
    field.text = "note C".to_owned();
    field.focus = true;
    assert_eq!(field.frame(vec![set_value(field.id, "spoken")]), "spoken");
    assert_eq!(field.undo(), "note C");
    assert_eq!(field.undo(), "note C");

    field.leave();
    field.password = true;
    field.frame(vec![set_value(field.id, "hunter2")]);
    assert!(field.history_is_empty());
}

#[test]
fn a_middle_click_paste_can_be_undone_in_its_own_text() {
    let paste = || Event::MiddleClickPaste {
        pos: pos2(30.0, 15.0),
        text: "pasted".to_owned(),
    };
    let mut field = Field::new("");
    field.frame(vec![Event::PointerMoved(pos2(30.0, 15.0))]);
    field.type_text("A");
    field.leave();
    field.run(vec![paste()], |field, ui| field.show_as_is(ui));
    assert!(field.text.contains("pasted"), "{:?}", field.text);
    assert_eq!(field.undo(), "A");

    field.leave();
    field.text = "B".to_owned();
    field.run(vec![paste()], |field, ui| field.show_as_is(ui));
    assert!(field.text.contains("pasted"), "{:?}", field.text);
    assert_eq!(field.undo(), "B");
    assert_eq!(field.undo(), "B");
}

/// Two windows of one application showing a field under the same id share its state, and each has
/// its own focus and counts its own passes.
#[test]
fn the_same_id_in_another_viewport_does_not_share_the_history() {
    let mut field = Field::new("");
    field.ctx.set_embed_viewports(false);
    let mut texts = [String::from("window A"), String::from("window B")];
    let windows = [ViewportId::ROOT, ViewportId::from_hash_of("second window")];
    let mut frame = |window: usize, events: Vec<Event>| {
        field.viewport = windows[window];
        field.text.clone_from(&texts[window]);
        field.run(events, |field, ui| {
            if window == 0 {
                // Keeps the second window, and its focus, alive.
                let builder = ViewportBuilder::default();
                ui.ctx()
                    .show_viewport_deferred(windows[1], builder, |_, _| {});
            }
            field.show(ui);
        });
        texts[window].clone_from(&field.text);
        texts[window].clone()
    };
    frame(0, vec![]);
    frame(1, vec![]);
    frame(0, vec![Event::Text(" typed".to_owned())]);
    // Their pass numbers follow each other as those of one window would.
    for _ in 0..4 {
        assert_eq!(frame(1, vec![undo()]), "window B");
        assert_eq!(frame(0, vec![undo()]), "window A typed");
    }
}

#[test]
fn a_history_set_by_the_application_is_kept_for_the_text_at_hand() {
    let mut field = Field::new("draft");
    field.type_text("!");
    field.leave();
    // A button outside the field changes the text and records the one before it.
    let mut state = TextEditState::load(&field.ctx, field.id).expect("stored");
    let mut undoer = state.undoer();
    undoer.add_undo(&(Default::default(), field.text.clone()));
    state.set_undoer(undoer);
    state.store(&field.ctx, field.id);
    field.text = "inserted".to_owned();
    assert_eq!(field.undo(), "draft!");

    // Also when the field was completed by the application in its last pass with the focus.
    field.frame(vec![]);
    field.text = "completed".to_owned();
    field.frame(vec![]);
    let mut state = TextEditState::load(&field.ctx, field.id).expect("stored");
    state.set_undoer(state.undoer());
    state.store(&field.ctx, field.id);
    field.leave();
    assert_eq!(field.undo(), "draft!");

    // Once: the next switch is judged as any other.
    field.leave();
    field.text = "another".to_owned();
    assert_eq!(field.undo(), "another");
}

#[test]
fn a_state_kept_per_document_brings_its_own_history() {
    let mut field = Field::new("note A");
    field.type_text(" typed");
    let state_a = TextEditState::load(&field.ctx, field.id).expect("stored");

    TextEditState::default().store(&field.ctx, field.id);
    field.text = "note B".to_owned();
    assert_eq!(field.undo(), "note B");

    state_a.store(&field.ctx, field.id);
    field.text = "note A typed".to_owned();
    assert_eq!(field.undo(), "note A");
}

#[test]
fn a_drag_value_edited_again_starts_from_its_new_value() {
    let ctx = Context::default();
    let mut value = 5;
    let mut time = 0.0;
    let mut frame = |value: &mut i32, focus: bool, events: Vec<Event>| {
        time += 2.0;
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 300.0))),
            time: Some(time),
            events,
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            let response = ui.add(DragValue::new(value));
            if focus && !response.has_focus() {
                response.request_focus();
            } else if !focus {
                response.surrender_focus();
            }
        });
        output.textures_delta.clear();
    };
    for events in [vec![], vec![], vec![Event::Text("7".to_owned())], vec![]] {
        frame(&mut value, true, events);
    }
    assert_eq!(value, 57);
    frame(&mut value, false, vec![]);
    value = 100;
    frame(&mut value, false, vec![]);
    for events in [vec![], vec![], vec![undo()], vec![undo()]] {
        frame(&mut value, true, events);
    }
    assert_eq!(value, 100);
}
