//! The suite's keyboard-reach check, for kittest tests.
//!
//! The suite's accessibility standard has two halves, and one call checks both: every input widget on
//! screen **has an accessible name**, and **Tab reaches** every enabled one, so the screen works
//! without a mouse.
//!
//! kittest has the name check too (`Harness::check_accessibility`, on by default), but it only runs
//! when the ui settles (`Harness::run`): a test that steps frame by frame (`run_steps`), or a screen
//! that keeps repainting, is never checked, and the result changes from one machine to another. Here
//! the names are read from the tree as it stands when the check is called.
//!
//! ```ignore
//! let mut harness = Harness::new_ui(|ui| my_screen(ui));
//! harness.run();
//! craft_a11y::assert_tab_reaches_all(&mut harness, "settings");
//! ```
//!
//! What is expected to take focus: every node with an input role (`egui::accessibility::is_input`)
//! that is enabled, not read-only and, while a modal is open, inside the top one (a popup the modal
//! opens is not checked). The role comes from the widget
//! (`WidgetInfo`), so a control drawn by hand that reports no role is invisible here as it is to a
//! screen reader: give it one with `Response::widget_info`. Rows a list culls off screen have no
//! node and are not checked.
//!
//! [`not_reached_by_tab`] returns the findings instead of panicking, and [`Options`] narrows the
//! check where a screen has a documented exception (items reached with the arrow keys).

use egui::accesskit::{NodeId, Role};
use egui_kittest::Harness;
use egui_kittest::kittest::NodeT;

/// What is wrong with the control of a [`Finding`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// Enabled, and a full round of Tab never gives it focus.
    NotReached,
    /// Tab does not move focus on from this control (a text editor that keeps Tab for itself,
    /// `TextEdit::lock_focus`), or brings it back here without passing the first stop again. The
    /// walk ends here: `unchecked` expected controls never had focus and are not listed. Skipping a
    /// role does not help; the control has to let go of Tab, or the test walks the screen without it.
    Trap { unchecked: usize },
    /// The last stop before focus was lost: the next press of Tab left nothing focused (the control
    /// it went to was rebuilt under another id, or something cleared the focus), and the press after
    /// it starts over from the first stop. `unchecked` expected controls never had focus and are not
    /// listed, as with a trap.
    Lost { unchecked: usize },
    /// No accessible name (a label, or a hint in an empty text field): a screen reader announces only
    /// the role. Reported for every input widget on screen, disabled ones included, whether or not
    /// Tab is expected to reach it.
    Unnamed,
}

/// One control that fails the check.
#[derive(Clone, Debug, PartialEq)]
pub struct Finding {
    pub problem: Problem,
    pub role: Role,
    /// The control's name, empty when it has none.
    pub name: String,
    /// Where it is on the screen, to find it when it has no name.
    pub rect: egui::Rect,
}

impl std::fmt::Display for Finding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let r = self.rect;
        write!(f, "{:?} {:?} at ({:.0},{:.0}) {:.0}x{:.0}", self.role, self.name, r.min.x, r.min.y, r.width(), r.height())?;
        match self.problem {
            Problem::NotReached => write!(f, " is not reached by Tab"),
            Problem::Trap { unchecked } => write!(f, " keeps focus when Tab is pressed; {unchecked} control(s) were not checked"),
            Problem::Lost { unchecked } => write!(f, " is the last stop before focus was lost; {unchecked} control(s) were not checked"),
            Problem::Unnamed => write!(f, " has no accessible name"),
        }
    }
}

/// What to check. The default expects focus on every input role but `Splitter`: the edges of a
/// resizable `egui::Window` are splitters that take no focus by design.
#[derive(Clone, Debug)]
pub struct Options {
    /// Roles not expected to take focus. Only for a documented exception: a role taken out also
    /// hides a hand-drawn control of that role with no keyboard handling at all.
    pub not_expected: Vec<Role>,
    /// Most Tab presses in the walk; a screen with more stops than this fails loudly instead of
    /// passing half-checked.
    pub max_tabs: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self { not_expected: vec![Role::Splitter], max_tabs: 500 }
    }
}

impl Options {
    /// Also does not expect focus on `roles` (Tab may still stop on them).
    #[must_use]
    pub fn without(mut self, roles: &[Role]) -> Self {
        self.not_expected.extend_from_slice(roles);
        self
    }

    /// Does not expect focus on the items of a composite widget that takes focus as a whole and
    /// moves inside with the arrow keys: list and menu options, menu items, tree items. The
    /// suite's command palette (`craft-palette`) is one.
    #[must_use]
    pub fn without_composite_items(self) -> Self {
        self.without(&[Role::ListBoxOption, Role::MenuListOption, Role::MenuItem, Role::MenuItemCheckBox, Role::MenuItemRadio, Role::TreeItem])
    }
}

/// A node as the check sees it.
struct Control {
    id: NodeId,
    role: Role,
    name: String,
    rect: egui::Rect,
    /// An input widget a screen reader would announce with no name (as kittest's own check: hidden
    /// and read-only nodes need none, and a text field's hint counts).
    unnamed: bool,
}

/// Every node on screen now, in tree order, with whether the check expects Tab to reach it.
fn nodes<State>(harness: &Harness<'_, State>, options: &Options) -> Vec<(Control, bool)> {
    // egui gives no focus outside the top modal, and does not mark those widgets disabled. The
    // modal's area is a node of the tree, with the layer's id.
    let modal = harness.ctx.memory(|m| m.top_modal_layer()).map(|layer| layer.id.accesskit_id());
    harness
        .root()
        .children_recursive()
        .map(|node| {
            let ak = node.accesskit_node();
            let role = ak.role();
            let input = egui::accessibility::is_input(role);
            // Only widgets are sure to have a rect.
            let rect = if input { node.rect() } else { egui::Rect::NOTHING };
            let in_modal = || modal.is_none_or(|modal| std::iter::successors(ak.parent(), |n| n.parent()).any(|n| n.locate().0 == modal));
            let expected = input
                && !options.not_expected.contains(&role)
                && !ak.is_disabled()
                // The raw flag, as in kittest's name check: a read-only text field takes no focus.
                && !ak.data().is_read_only()
                && in_modal();
            let name = ak.label().unwrap_or_default();
            // The raw placeholder: the consumer hides it once the field has text.
            let hint = ak.data().placeholder().is_some_and(|hint| !hint.trim().is_empty());
            let unnamed = input && !ak.is_hidden() && !ak.data().is_read_only() && name.trim().is_empty() && !hint;
            (Control { id: ak.locate().0, role, name, rect, unnamed }, expected)
        })
        .collect()
}

/// Returns the input widgets on screen with no accessible name ([`Problem::Unnamed`]), then presses
/// Tab until focus is back on the first stop and returns the expected controls that never had
/// focus, or the one that would not let focus go ([`Problem::Trap`]).
///
/// The walk moves focus and fires the screen's focus handlers: run it last, or on a harness of its
/// own. What is expected is read before the first press; a control that is gone when the walk ends
/// (an inline editor that closes when it loses focus) is not reported, and one that only appears
/// on focus is not checked.
///
/// # Panics
/// When the walk does not close within `max_tabs` presses: the screen has more stops than the
/// limit, or every press lands on a node that did not exist before.
pub fn not_reached_by_tab<State>(harness: &mut Harness<'_, State>, options: &Options) -> Vec<Finding> {
    let before = nodes(harness, options);
    let mut findings: Vec<Finding> = before
        .iter()
        .filter(|(c, _)| c.unnamed)
        .map(|(c, _)| Finding { problem: Problem::Unnamed, role: c.role, name: String::new(), rect: c.rect })
        .collect();
    let wanted: Vec<Control> = before.into_iter().filter_map(|(c, expected)| expected.then_some(c)).collect();
    if wanted.is_empty() {
        return findings;
    }
    let mut visited: Vec<NodeId> = Vec::new();
    let mut trap = None;
    let mut lost = false;
    let mut closed = false;
    // Presses in a row that left nothing focused: a screen with nothing to focus never leaves it.
    let mut idle = 0;
    for _ in 0..options.max_tabs {
        harness.key_press(egui::Key::Tab);
        harness.run_steps(2);
        let Some(id) = harness.ctx.memory(|m| m.focused()).map(|id| id.accesskit_id()) else {
            idle += 1;
            // A press that leaves nothing focused after a stop: the stop it went to is gone.
            lost |= !visited.is_empty();
            if idle == 3 {
                closed = true;
                break;
            }
            continue;
        };
        idle = 0;
        if !visited.contains(&id) {
            visited.push(id);
            continue;
        }
        let keeps_tab = harness.ctx.memory(|m| m.focus_lock_filter()).is_some_and(|filter| filter.tab);
        // Back on the first stop is a full round, unless the stop itself swallowed the Tab.
        if keeps_tab || visited.first() != Some(&id) {
            trap = Some(id);
        }
        closed = true;
        break;
    }
    assert!(closed, "the Tab walk did not close in {} presses ({} stops so far)", options.max_tabs, visited.len());

    let now = nodes(harness, options);
    let missed: Vec<Control> = wanted.into_iter().filter(|c| !visited.contains(&c.id) && now.iter().any(|(n, _)| n.id == c.id)).collect();
    // Focus that vanished mid-walk hides what comes after it, like a trap; with nothing missed the
    // idle press was the end of the round.
    let lost_at = if lost && !missed.is_empty() { visited.last().copied() } else { None };
    if let Some(id) = trap.or(lost_at) {
        let unchecked = missed.len();
        let at = now.into_iter().map(|(c, _)| c).find(|c| c.id == id);
        let (role, name, rect) = at.map_or((Role::Unknown, String::new(), egui::Rect::NOTHING), |c| (c.role, c.name, c.rect));
        let problem = if trap.is_some() { Problem::Trap { unchecked } } else { Problem::Lost { unchecked } };
        findings.push(Finding { problem, role, name, rect });
        return findings;
    }
    findings.extend(missed.into_iter().map(|c| Finding { problem: Problem::NotReached, role: c.role, name: c.name, rect: c.rect }));
    findings
}

/// [`not_reached_by_tab`] with the default [`Options`], failing the test with one line per finding.
///
/// # Panics
/// When a control has no name or Tab does not reach an expected one. `screen` names the screen in the message.
pub fn assert_tab_reaches_all<State>(harness: &mut Harness<'_, State>, screen: &str) {
    assert_tab_reaches_all_with(harness, screen, &Options::default());
}

/// [`assert_tab_reaches_all`] with `options`.
///
/// # Panics
/// As [`assert_tab_reaches_all`].
pub fn assert_tab_reaches_all_with<State>(harness: &mut Harness<'_, State>, screen: &str, options: &Options) {
    let findings = not_reached_by_tab(harness, options);
    let lines: Vec<String> = findings.iter().map(ToString::to_string).collect();
    assert!(findings.is_empty(), "{screen}: keyboard and name check failed ({} finding(s)):\n{}", findings.len(), lines.join("\n"));
}

#[cfg(test)]
mod tests;
