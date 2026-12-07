use egui::accesskit::Role;
use egui_kittest::Harness;

use super::{Finding, Options, Problem, assert_tab_reaches_all, not_reached_by_tab};

fn harness(ui: impl FnMut(&mut egui::Ui) + 'static) -> Harness<'static> {
    let mut harness = Harness::builder().with_size(egui::vec2(400.0, 300.0)).build_ui(ui);
    harness.run();
    harness
}

fn check(ui: impl FnMut(&mut egui::Ui) + 'static) -> Vec<Finding> {
    not_reached_by_tab(&mut harness(ui), &Options::default())
}

/// A hand-drawn control: it reports a role and a name, and never takes focus.
fn drawn_by_hand(ui: &mut egui::Ui, role: Role) {
    let (_, response) = ui.allocate_exact_size(egui::vec2(80.0, 20.0), egui::Sense::hover());
    response.widget_info(|| egui::WidgetInfo::labeled(role, true, "Drawn by hand"));
}

#[derive(Default)]
struct Form {
    name: String,
    notes: String,
    agree: bool,
}

/// Standard widgets all take focus: nothing to report.
#[test]
fn a_screen_of_standard_widgets_passes() {
    let mut form = Form::default();
    let found = check(move |ui| {
        let label = ui.label("Name");
        ui.text_edit_singleline(&mut form.name).labelled_by(label.id);
        ui.checkbox(&mut form.agree, "I agree");
        let _ = ui.button("Save");
    });
    assert_eq!(found, Vec::new());
}

/// A control that reports a role but never takes focus is out of the keyboard's reach.
#[test]
fn a_control_that_takes_no_focus_is_not_reached() {
    let found = check(|ui| {
        let _ = ui.button("First");
        drawn_by_hand(ui, Role::Button);
        let _ = ui.button("Last");
    });
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!((found[0].problem, found[0].role, found[0].name.as_str()), (Problem::NotReached, Role::Button, "Drawn by hand"));
}

/// With nothing else to focus the walk still ends (three presses with no focus), and reports.
#[test]
fn a_lone_unfocusable_control_is_reported_without_walking_to_the_limit() {
    let mut h = harness(|ui| drawn_by_hand(ui, Role::Slider));
    let found = not_reached_by_tab(&mut h, &Options { max_tabs: 3, ..Options::default() });
    assert_eq!(found.len(), 1, "{found:?}");
}

/// Focus that only ever lands on the same stop is a full round, closed on the second press.
#[test]
fn a_single_stop_closes_the_walk() {
    let mut h = harness(|ui| {
        let _ = ui.button("Only");
    });
    assert_eq!(not_reached_by_tab(&mut h, &Options { max_tabs: 2, ..Options::default() }), Vec::new());
}

/// Disabled and read-only controls take no focus, and that is not a finding.
#[test]
fn disabled_and_read_only_controls_are_not_expected() {
    let mut form = Form::default();
    let found = check(move |ui| {
        let _ = ui.button("First");
        ui.add_enabled(false, egui::Button::new("Off"));
        let label = ui.label("Notes");
        ui.add(egui::TextEdit::singleline(&mut form.notes).interactive(false)).labelled_by(label.id);
    });
    assert_eq!(found, Vec::new());
}

/// The edges of a resizable window are splitters that take no focus by design.
#[test]
fn a_resizable_window_passes() {
    let found = check(|ui| {
        egui::Window::new("Tools").resizable(true).show(ui.ctx(), |ui| {
            let _ = ui.button("Inside");
        });
    });
    assert_eq!(found, Vec::new());
}

/// A role taken out is not reported; the others still are.
#[test]
fn an_exception_leaves_only_its_roles_out() {
    let mut h = harness(|ui| {
        drawn_by_hand(ui, Role::ListBoxOption);
        drawn_by_hand(ui, Role::Slider);
    });
    let found = not_reached_by_tab(&mut h, &Options::default().without_composite_items());
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].role, Role::Slider);
}

/// An editor that keeps Tab for itself is one finding, not one per control after it.
#[test]
fn an_editor_that_keeps_tab_is_a_trap() {
    let mut form = Form::default();
    let found = check(move |ui| {
        let _ = ui.button("Before");
        let label = ui.label("Notes");
        ui.add(egui::TextEdit::multiline(&mut form.notes).lock_focus(true)).labelled_by(label.id);
        let _ = ui.button("After");
        let _ = ui.button("Last");
    });
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!((found[0].problem, found[0].role), (Problem::Trap { unchecked: 2 }, Role::MultilineTextInput));
}

/// The same editor as the only stop is still a trap, though focus is back where the walk began.
#[test]
fn a_trap_on_the_first_stop_is_still_a_trap() {
    let mut form = Form::default();
    let found = check(move |ui| {
        let label = ui.label("Notes");
        ui.add(egui::TextEdit::multiline(&mut form.notes).lock_focus(true)).labelled_by(label.id);
        let _ = ui.button("After");
    });
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].problem, Problem::Trap { unchecked: 1 });
}

/// With a modal open, only what is in it is expected: egui gives no focus behind it.
#[test]
fn controls_behind_a_modal_are_not_expected() {
    let found = check(|ui| {
        let _ = ui.button("Behind");
        egui::Modal::new(egui::Id::unique("confirm")).show(ui.ctx(), |ui| {
            let _ = ui.button("OK");
            drawn_by_hand(ui, Role::Button);
        });
    });
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].name, "Drawn by hand");
}

/// A control that is gone when the walk ends is not reported.
#[test]
fn a_control_that_leaves_with_focus_is_not_reported() {
    let found = check(|ui| {
        let first = ui.button("First");
        if !first.has_focus() && ui.memory(|m| m.focused().is_none()) {
            drawn_by_hand(ui, Role::Button);
        }
    });
    assert_eq!(found, Vec::new());
}

#[test]
#[should_panic(expected = "settings: keyboard and name check failed (1 finding(s)):\nSlider \"Drawn by hand\"")]
fn the_assertion_names_the_screen_and_the_control() {
    let mut h = harness(|ui| {
        let _ = ui.button("First");
        drawn_by_hand(ui, Role::Slider);
    });
    assert_tab_reaches_all(&mut h, "settings");
}

/// A widget with no name is reported whether or not the ui settled, and without stopping the walk:
/// the control Tab does not reach is still listed. A hint names an empty text field.
#[test]
fn a_control_without_a_name_is_reported() {
    let (mut text, mut hinted, mut value) = (String::new(), String::new(), 1.0_f32);
    // No `run`: kittest's own name check never ran on this harness.
    let mut h = Harness::builder().with_size(egui::vec2(400.0, 300.0)).with_accessibility_check(false).build_ui(move |ui| {
        ui.text_edit_singleline(&mut text);
        ui.add(egui::TextEdit::singleline(&mut hinted).hint_text("Search"));
        ui.add_enabled(false, egui::DragValue::new(&mut value));
        drawn_by_hand(ui, Role::Button);
    });
    h.run_steps(2);
    let found = not_reached_by_tab(&mut h, &Options::default());
    let got: Vec<(Problem, Role)> = found.iter().map(|f| (f.problem, f.role)).collect();
    assert_eq!(got, [(Problem::Unnamed, Role::TextInput), (Problem::Unnamed, Role::SpinButton), (Problem::NotReached, Role::Button)], "{found:?}");
    assert!(found[0].to_string().ends_with("has no accessible name"), "{}", found[0]);
}

/// A control rebuilt under a new id every frame drops the focus it was given: the walk ends there,
/// and says where, instead of listing the rest of the screen as out of reach.
#[test]
fn focus_lost_mid_walk_is_reported_at_the_last_stop() {
    let mut frame = 0_u64;
    // Stepped, not run: a screen that changes every frame never settles.
    let mut h = Harness::builder().with_size(egui::vec2(400.0, 300.0)).build_ui(move |ui| {
        frame += 1;
        let _ = ui.button("First");
        ui.push_id(frame, |ui| ui.button("Reborn"));
        let _ = ui.button("Last");
    });
    h.run_steps(2);
    let found = not_reached_by_tab(&mut h, &Options::default());
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!((found[0].problem, found[0].name.as_str()), (Problem::Lost { unchecked: 1 }, "First"), "{found:?}");
}
