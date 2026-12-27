use alloc::string::String;
use alloc::sync::Arc;

use epaint::text::cursor::CCursor;

use crate::mutex::Mutex;

use crate::{
    Context, IMEPurpose, Id, Vec2, ViewportId,
    output::{IMESurroundingText, ImeChangeCause},
    text_selection::{CCursorRange, TextCursorState},
};

pub type TextEditUndoer = crate::util::undoer::Undoer<(CCursorRange, String)>;

/// The text edit state stored between frames.
///
/// Attention: You also need to `store` the updated state.
/// ```
/// # egui::__run_test_ui(|ui| {
/// # let mut text = String::new();
/// use egui::text::{CCursor, CCursorRange};
///
/// let mut output = egui::TextEdit::singleline(&mut text).show(ui);
///
/// // Create a new selection range
/// let min = CCursor::new(0);
/// let max = CCursor::new(0);
/// let new_range = CCursorRange::two(min, max);
///
/// // Update the state
/// output.state.cursor.set_char_range(Some(new_range));
/// // Store the updated state
/// output.state.store(ui.ctx(), output.response.id);
/// # });
/// ```
#[derive(Clone, Default)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct TextEditState {
    /// Controls the text selection.
    pub cursor: TextCursorState,

    /// The purpose of the cursor.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) cursor_purpose: TextEditCursorPurpose,

    /// Wrapped in Arc for cheaper clones.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) undoer: Arc<Mutex<TextEditUndoer>>,

    /// The last pass that handled input with the focus, while the focus stays: an editing session.
    #[cfg_attr(feature = "serde", serde(skip))]
    undo_session: Option<UndoPass>,

    /// Has the application replaced the text during the session?
    #[cfg_attr(feature = "serde", serde(skip))]
    undo_replaced: UndoReplaced,

    /// In the last pass a pointer button was down, or released, that was not pressed on the field.
    #[cfg_attr(feature = "serde", serde(skip))]
    undo_press_elsewhere: bool,

    /// The history ends with an edit of [`Self::record_edit`], not yet an undo point.
    #[cfg_attr(feature = "serde", serde(skip))]
    undo_recorded: bool,

    /// The field was last shown as a password field.
    #[cfg_attr(feature = "serde", serde(skip))]
    undo_password_field: bool,

    /// The history has text typed in a password field.
    #[cfg_attr(feature = "serde", serde(skip))]
    undo_has_password: bool,

    /// The application set the history itself, and no input was handled since.
    #[cfg_attr(feature = "serde", serde(skip))]
    undo_set_by_app: bool,

    // Text offset within the widget area.
    // Used for sensing and singleline text clipping.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) text_offset: Vec2,

    /// When did the user last press a key or click on the `TextEdit`.
    /// Used to pause the cursor animation when typing.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) last_interaction_time: f64,

    /// The selection last sent with [`crate::OutputCommand::TextSelectionSettled`].
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) reported_selection: Option<CCursorRange>,

    /// Identifies one focused IME context for this widget.
    ///
    /// [`Self::update_ime_context`] increments this when the widget gains focus or its IME
    /// purpose changes. Ordinary edits keep the same generation.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) ime_context_generation: u64,

    /// Whether this widget was the focused IME owner in the previous frame.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) ime_context_focused: bool,

    /// Last pass that actually showed this editor, including discarded passes.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) ime_last_seen_pass: Option<u64>,

    /// The IME purpose seen while focused, used to detect a purpose transition.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) ime_context_purpose: IMEPurpose,

    // Change-cause tracking intentionally mirrors the public `ImeContextTracker` contract,
    // but is stored in the widget's existing persisted state instead of a tracker instance.
    // A `TextEdit` is one widget among possibly many in a viewport, its state already spans
    // frames/passes, and only the focused widget may observe IME events. A per-widget copy of
    // the small frame/receipt state avoids a second generation source and keeps the existing
    // owner/generation/pre-edit lifecycle intact. Snapshots are bounded by
    // `IMESurroundingText::from_text`; no whole-document copy is made here.
    /// Last committed snapshot observed for this editor's focused IME context.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) ime_baseline: IMESurroundingText,

    /// Context generation that produced [`Self::ime_baseline`].
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) ime_baseline_generation: u64,

    /// Frame whose cause accumulation is stored in the fields below.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) ime_cause_frame_nr: Option<u64>,

    /// Whether an application-origin edit occurred anywhere in the current frame.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) ime_cause_origin_other: bool,

    /// Cause reported by the most recent observation in the current frame.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) ime_cause_last: Option<ImeChangeCause>,

    /// Compressed chain of accepted IME receipts for the current pass.
    ///
    /// Cleared after every observation; `origin_other` and `last_cause` survive all discarded
    /// passes of the frame. The chain keeps only its first `before` and latest `after`, so a
    /// batch of many commits cannot retain an unbounded number of bounded snapshots.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) ime_cause_receipt_chain: Option<ImeReceiptChain>,
}

/// A pass of a viewport, as [`Context::cumulative_pass_nr`] counts them.
pub(crate) type UndoPass = (ViewportId, u64);

/// Whether the history may hold another text because the application replaced it under the focus.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum UndoReplaced {
    #[default]
    No,

    /// Right before the last pass of the session: it matters only if the session ends there.
    LastPass,

    /// During a press outside of the field: it matters until the session ends. The focus leaves on a
    /// click, so when the button is released, or not at all if the press was too long or a drag.
    ByPress,
}

impl TextEditState {
    pub fn load(ctx: &Context, id: Id) -> Option<Self> {
        ctx.data_mut(|d| d.get_persisted(id))
    }

    pub fn store(self, ctx: &Context, id: Id) {
        ctx.data_mut(|d| d.insert_persisted(id, self));
    }

    pub fn undoer(&self) -> TextEditUndoer {
        self.undoer.lock().clone()
    }

    /// Replace the undo history. It is taken to belong to the text the field shows next, even if
    /// that text is not its latest state.
    pub fn set_undoer(&mut self, undoer: TextEditUndoer) {
        *self.undoer.lock() = undoer;
        self.undo_has_password = false;
        self.undo_replaced = UndoReplaced::No;
        self.undo_set_by_app = true;
    }

    /// Forget the undo history.
    ///
    /// Needed only when the application puts another text (another item, another document) in a
    /// field that keeps the focus and is shown in every pass: that looks like the application
    /// changing the text being typed. In every other case [`crate::TextEdit`] does it by itself.
    pub fn clear_undoer(&mut self) {
        self.set_undoer(TextEditUndoer::default());
    }

    /// Tell the field `id` that the application itself edited its text, from `before` to `after`:
    /// a button that inserts something, for example.
    ///
    /// The edit becomes one undo step. Without this call the field takes a text changed while it did
    /// not have the focus for another item's, and drops its history. If `before` is not the text the
    /// field left, only this edit can be undone. If the field then shows a text other than `after`,
    /// nothing can. Does nothing for a [`crate::TextEdit::password`] field or one never shown.
    ///
    /// `before` must be the field's own text: undo shows it again.
    ///
    /// While a pointer button pressed outside of the field is down (dragging over cells to point at
    /// them, for example), record every change, in each pass of the drag. A single one left out looks
    /// like another item's text, and the whole history is dropped when the focus leaves. Each recorded
    /// change is one undo step, within the limit of [`crate::util::undoer::Settings::max_undos`].
    ///
    /// The state is stored by this call: load it after, not before, to also move the cursor.
    ///
    /// This locks the [`Context`], so calling it inside a closure given to one of its accessors
    /// (`ui.input_mut(…)`, `ctx.data_mut(…)`) deadlocks.
    pub fn record_edit(ctx: &Context, id: Id, before: &str, after: &str) {
        let Some(mut state) = Self::load(ctx, id) else {
            return;
        };
        if state.undo_password_field || before == after {
            return;
        }
        if state.take_is_other_text(before) {
            state.forget_undo_history();
        }
        let time = ctx.input(|i| i.time);
        let before = state.undo_state(before);
        state.undoer.lock().add_undo(&before);
        state.feed_undoer(time, after);
        state.undo_recorded = true;
        state.store(ctx, id);
    }

    /// Is `text` not the one the history ends with? Never so for a history the application just set.
    fn take_is_other_text(&mut self, text: &str) -> bool {
        !core::mem::take(&mut self.undo_set_by_app)
            && self
                .undoer
                .lock()
                .latest_state()
                .is_some_and(|(_, latest)| latest != text)
    }

    /// Call before `text` is edited: drops the history if it is of another text.
    ///
    /// `pass` is the current one if the widget has the focus, `None` for an edit without it. A
    /// session starts when the focus arrives and when the widget comes back after a pass it was
    /// not shown in. The text is then expected to be the one the history ends with. Within a
    /// session a different text is the application completing or formatting what is typed.
    pub(crate) fn begin_undo_pass(
        &mut self,
        text: &str,
        password: bool,
        pass: Option<UndoPass>,
        gained_focus: bool,
    ) {
        let session_goes_on = match (self.undo_session, pass) {
            (Some((last_viewport, last)), Some((viewport, pass))) => {
                last_viewport == viewport
                    && (last == pass || (last.checked_add(1) == Some(pass) && !gained_focus))
            }
            _ => false,
        };
        let is_other_text = self.take_is_other_text(text);
        if !session_goes_on {
            if is_other_text
                || password
                || self.undo_has_password
                || self.undo_replaced != UndoReplaced::No
            {
                self.forget_undo_history();
            }
            self.undo_replaced = UndoReplaced::No;
        } else if self.undo_replaced != UndoReplaced::ByPress {
            self.undo_replaced = if is_other_text {
                UndoReplaced::LastPass
            } else {
                UndoReplaced::No
            };
        }
        if core::mem::take(&mut self.undo_recorded) && !self.cursor.is_empty() {
            // Only now: with the cursor of before the edit, the first undo would just move it back.
            let recorded = self.undo_state(text);
            self.undoer.lock().add_undo(&recorded);
        }
        self.undo_has_password |= password;
        self.undo_session = pass;
    }

    /// Call at the end of every pass, with that pass if the widget still has the focus.
    ///
    /// The end of a session drops the history of a password field, and the history of a text the
    /// application replaced right before the session's last pass or during a press outside of the
    /// field (`press_elsewhere`, the pass of the release included): another item was picked, on the
    /// press, on a drag or on the click, and the focus leaves later than the text.
    pub(crate) fn end_undo_pass(
        &mut self,
        password: bool,
        pass: Option<UndoPass>,
        press_elsewhere: bool,
    ) {
        // The text may have been replaced after the field was shown in the last pass.
        let pressed = core::mem::replace(&mut self.undo_press_elsewhere, press_elsewhere);
        self.undo_password_field = password;
        if pass.is_some() && self.undo_session == pass {
            if self.undo_replaced == UndoReplaced::LastPass && (press_elsewhere || pressed) {
                self.undo_replaced = UndoReplaced::ByPress;
            }
            return;
        }
        if password || self.undo_has_password || self.undo_replaced != UndoReplaced::No {
            self.forget_undo_history();
        }
        self.undo_replaced = UndoReplaced::No;
        self.undo_session = None;
    }

    /// Feed the history with the text around an edit made outside of the keyboard events.
    pub(crate) fn feed_undoer(&self, time: f64, text: &str) {
        let state = self.undo_state(text);
        self.undoer.lock().feed_state(time, &state);
    }

    /// `text` with the cursor, for the history.
    ///
    /// The cursor may still be that of a longer text. Past the end of `text` it would never compare
    /// equal to the one the field shows, which is clamped, and every undo would stop there.
    fn undo_state(&self, text: &str) -> (CCursorRange, String) {
        let mut cursor_range = self.cursor.char_range().unwrap_or_default();
        let end = CCursor::new(text.chars().count()).index;
        for cursor in [&mut cursor_range.primary, &mut cursor_range.secondary] {
            cursor.index = cursor.index.min(end);
        }
        (cursor_range, text.to_owned())
    }

    fn forget_undo_history(&mut self) {
        self.undoer.lock().forget();
        self.undo_has_password = false;
    }

    /// The IME composition under way: the character range of the pre-edit (marked) text in the
    /// buffer, and that text. `None` when nothing is composing.
    ///
    /// While composing, the buffer holds the pre-edit text as well as the committed text. A
    /// widget that wraps a [`crate::TextEdit`] removes this range to get the committed text, and
    /// shows the same buffer again in the next pass so the composition goes on.
    ///
    /// A composition belongs to one IME context: it ends when the editor runs without the focus,
    /// and when a new context starts (the editor gains the focus, comes back after a pass it was
    /// not shown in, or changes its IME purpose). Its pre-edit text then stays in the buffer as
    /// typed text.
    pub fn preedit(&self) -> Option<(core::ops::Range<usize>, &str)> {
        match &self.cursor_purpose {
            TextEditCursorPurpose::Selection => None,
            TextEditCursorPurpose::ImeComposition {
                preedit_range,
                preedit_text,
                ..
            } => Some((preedit_range.clone(), preedit_text.as_str())),
        }
    }

    /// Update the IME owner/focus epoch and return the current context generation.
    ///
    /// The generation is stable through ordinary text and selection updates. It changes when
    /// this widget acquires focus, reappears after a pass it was not shown in, or changes its IME
    /// purpose while focused. A new context ends the composition of the old one.
    pub(crate) fn update_ime_context(
        &mut self,
        focused: bool,
        gained_focus: bool,
        purpose: IMEPurpose,
        pass_nr: u64,
    ) -> u64 {
        if focused {
            // A hidden editor cannot update its per-widget focus flag. Consult actual focus
            // transitions too, and treat reappearance after an absent pass as a new context.
            let new_pass = self.ime_last_seen_pass != Some(pass_nr);
            let was_absent = self
                .ime_last_seen_pass
                .is_some_and(|last| last != pass_nr && last.checked_add(1) != Some(pass_nr));
            let context_changed = !self.ime_context_focused
                || self.ime_context_purpose != purpose
                || (new_pass && gained_focus)
                || was_absent;
            if context_changed {
                self.ime_context_generation =
                    crate::ime_context::next_context_generation().unwrap_or(0);
                if self.cursor_purpose.is_ime_composition() {
                    // The cursor spans the pre-edit text; it stays at its end, as typed text.
                    self.cursor_purpose = TextEditCursorPurpose::Selection;
                    let collapsed = self
                        .cursor
                        .char_range()
                        .map(|r| CCursorRange::one(r.primary));
                    self.cursor.set_char_range(collapsed);
                }
            }
            self.ime_context_purpose = purpose;
            self.ime_context_focused = true;
        } else {
            self.ime_context_focused = false;
        }
        self.ime_last_seen_pass = Some(pass_nr);
        self.ime_context_generation
    }

    /// Reset frame-scoped cause accumulation when a new frame starts.
    fn ensure_ime_cause_frame(&mut self, frame_nr: u64) {
        if self.ime_cause_frame_nr != Some(frame_nr) {
            self.ime_cause_frame_nr = Some(frame_nr);
            self.ime_cause_origin_other = false;
            self.ime_cause_last = None;
            self.ime_cause_receipt_chain = None;
        }
    }

    /// Record one accepted IME commit/delete-surrounding mutation.
    ///
    /// The receipt is accepted only when `before` differs from `after` and continues the
    /// frame's receipt chain from the last observed baseline. A mismatch marks the frame
    /// [`ImeChangeCause::Other`]. A no-op mutation is ignored without poisoning the frame.
    pub(crate) fn note_ime_input_method_apply(
        &mut self,
        frame_nr: u64,
        before: IMESurroundingText,
        after: IMESurroundingText,
    ) -> bool {
        self.ensure_ime_cause_frame(frame_nr);
        if before == after {
            return false;
        }

        let chain_is_valid = self
            .ime_cause_receipt_chain
            .as_ref()
            .map_or(before == self.ime_baseline, |chain| {
                chain.continues(&self.ime_baseline, &before)
            });

        if !chain_is_valid {
            self.ime_cause_origin_other = true;
            self.ime_cause_last = Some(ImeChangeCause::Other);
            self.ime_cause_receipt_chain = None;
            return false;
        }

        if let Some(chain) = &mut self.ime_cause_receipt_chain {
            chain.push(after);
        } else {
            self.ime_cause_receipt_chain = Some(ImeReceiptChain {
                first_before: before,
                last_after: after,
                count: 1,
            });
        }
        true
    }

    /// Record an application-origin mutation in this frame.
    ///
    /// This covers ordinary typing, paste, undo/redo, accessibility or toolbar edits, and a
    /// document mutation performed between frames. Once set, `Other` dominates every later
    /// change in the same frame, including discarded layout passes.
    pub(crate) fn note_ime_application_change(&mut self, frame_nr: u64) {
        self.ensure_ime_cause_frame(frame_nr);
        self.ime_cause_origin_other = true;
        self.ime_cause_last = Some(ImeChangeCause::Other);
        self.ime_cause_receipt_chain = None;
    }

    /// Observe the committed snapshot once at the end of a focused pass.
    ///
    /// The returned cause is [`ImeChangeCause::Other`] for context transitions and for any
    /// change not proven by an exact chain of accepted IME receipts. An unchanged pass keeps
    /// the frame's first cause; a changed pass always builds a new descriptor.
    pub(crate) fn observe_ime_committed(
        &mut self,
        frame_nr: u64,
        generation: u64,
        snapshot: &IMESurroundingText,
    ) -> ImeChangeCause {
        self.ensure_ime_cause_frame(frame_nr);

        if self.ime_baseline_generation != generation {
            // Focus/purpose/absence transition: no receipt from a previous context can apply.
            self.ime_baseline_generation = generation;
            self.ime_baseline = snapshot.clone();
            self.ime_cause_origin_other = true;
            self.ime_cause_last = Some(ImeChangeCause::Other);
            self.ime_cause_receipt_chain = None;
            return ImeChangeCause::Other;
        }

        let previous = core::mem::replace(&mut self.ime_baseline, snapshot.clone());
        let changed = previous != *snapshot;
        let cause = if changed {
            let receipts_are_exact = self
                .ime_cause_receipt_chain
                .as_ref()
                .is_some_and(|chain| chain.is_exact(&previous, snapshot));
            let cause = if self.ime_cause_origin_other {
                ImeChangeCause::Other
            } else if receipts_are_exact {
                ImeChangeCause::InputMethod
            } else {
                ImeChangeCause::Other
            };
            if cause == ImeChangeCause::Other {
                self.ime_cause_origin_other = true;
            }
            self.ime_cause_last = Some(cause);
            cause
        } else {
            self.ime_cause_last.unwrap_or(ImeChangeCause::Other)
        };

        // Receipts belong to one pass. Keep `origin_other` and `last_cause` for the rest of
        // this frame's discarded passes.
        self.ime_cause_receipt_chain = None;
        cause
    }
}

/// Compressed chain of accepted IME receipts for one pass.
///
/// Every intermediate link was already validated when it was accepted, so only the first
/// `before` (to re-check the observed baseline) and the latest `after` are needed. `count` is
/// diagnostic/test state and does not grow the retained snapshot storage.
#[derive(Clone, Debug)]
pub(crate) struct ImeReceiptChain {
    first_before: IMESurroundingText,
    last_after: IMESurroundingText,
    count: usize,
}

impl ImeReceiptChain {
    fn continues(&self, baseline: &IMESurroundingText, before: &IMESurroundingText) -> bool {
        self.first_before == *baseline && self.last_after == *before
    }

    fn is_exact(&self, baseline: &IMESurroundingText, current: &IMESurroundingText) -> bool {
        self.count > 0 && self.first_before == *baseline && self.last_after == *current
    }

    fn push(&mut self, after: IMESurroundingText) {
        self.last_after = after;
        self.count = self.count.saturating_add(1);
    }
}

#[derive(Clone, Default)]
pub(crate) enum TextEditCursorPurpose {
    /// The cursor is used for text selection.
    #[default]
    Selection,

    /// The cursor is used for IME composition. Its direction is irrelevant in
    /// this case.
    ImeComposition {
        /// An optional cursor/segment within the composing text itself,
        /// relative to the start of the composing region. Its direction is
        /// irrelevant.
        ///
        /// When `None`, no active range is displayed.
        active_range: Option<core::ops::Range<CCursor>>,

        /// The character range of the pre-edit text in the current buffer.
        ///
        /// This is kept separately because the visible cursor can move inside the composition.
        /// Surrounding text must exclude the whole pre-edit without relying on the current
        /// cursor selection.
        preedit_range: core::ops::Range<usize>,

        /// The exact pre-edit text last written at `preedit_range`.
        ///
        /// Used to detect an out-of-band `TextBuffer` mutation between passes. If the buffer no
        /// longer contains this text at the recorded range, the composition is stale and must be
        /// reset before the next surrounding-text payload is built.
        preedit_text: String,
    },
}

impl TextEditCursorPurpose {
    pub(crate) fn is_selection(&self) -> bool {
        matches!(self, Self::Selection)
    }

    pub(crate) fn is_ime_composition(&self) -> bool {
        matches!(self, Self::ImeComposition { .. })
    }

    /// Does the buffer still contain the recorded pre-edit at its recorded character range?
    ///
    /// A `Selection` purpose has no composition to validate. Invalid ranges or different text
    /// mean the application changed the `TextBuffer` out of band; the next payload must not use
    /// the stale range to remove committed bytes.
    pub(crate) fn preedit_matches(&self, text: &str) -> bool {
        match self {
            Self::Selection => true,
            Self::ImeComposition {
                preedit_range,
                preedit_text,
                ..
            } => slice_char_range(text, preedit_range) == Some(preedit_text.as_str()),
        }
    }

    /// Refresh the remembered pre-edit text from the current buffer.
    pub(crate) fn refresh_preedit_text(&mut self, text: &str) {
        if let Self::ImeComposition {
            preedit_range,
            preedit_text,
            ..
        } = self
        {
            *preedit_text = slice_char_range(text, preedit_range)
                .unwrap_or_default()
                .to_owned();
        }
    }
}

/// Slice `text` by a character range without panicking on an out-of-bounds or reversed range.
fn slice_char_range<'a>(text: &'a str, range: &core::ops::Range<usize>) -> Option<&'a str> {
    if range.start > range.end {
        return None;
    }
    let start = byte_index_from_char_index(text, range.start)?;
    let end = byte_index_from_char_index(text, range.end)?;
    text.get(start..end)
}

/// Return the UTF-8 byte offset of a character index, including the end-of-string position.
fn byte_index_from_char_index(text: &str, char_index: usize) -> Option<usize> {
    if char_index == 0 {
        return Some(0);
    }
    text.char_indices()
        .nth(char_index)
        .map(|(byte_index, _)| byte_index)
        .or_else(|| (text.chars().count() == char_index).then_some(text.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preedit_reports_the_marked_text_and_its_range_until_the_commit() {
        use crate::{Event, ImeEvent, RawInput, TextEdit};

        let ctx = Context::default();
        let id = Id::unique("preedit-field");
        let mut text = String::from("ab");
        let mut frame = |events: Vec<Event>| {
            let mut state = None;
            let mut output = ctx.run_ui(
                RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    ui.memory_mut(|mem| mem.request_focus(id));
                    let output = TextEdit::singleline(&mut text)
                        .id(id)
                        .cursor_at_end(true)
                        .show(ui);
                    state = Some(output.state);
                },
            );
            output.textures_delta.clear();
            state.expect("the field was shown")
        };
        let preedit = |text: &str| {
            Event::Ime(ImeEvent::Preedit {
                text: text.to_owned(),
                active_range_chars: None,
            })
        };

        assert_eq!(frame(vec![]).preedit(), None);
        assert_eq!(frame(vec![preedit("に")]).preedit(), Some((2..3, "に")));
        assert_eq!(frame(vec![preedit("にほ")]).preedit(), Some((2..4, "にほ")));
        let loaded = TextEditState::load(&ctx, id).expect("stored");
        assert_eq!(loaded.preedit(), Some((2..4, "にほ")));
        let committed = frame(vec![Event::Ime(ImeEvent::Commit("日本".to_owned()))]);
        assert_eq!(committed.preedit(), None);
        assert_eq!(text, "ab日本");
    }

    #[test]
    fn a_composition_ends_when_its_editor_comes_back_after_a_pass_without_it() {
        use crate::{Event, ImeEvent, Key, Modifiers, RawInput, TextEdit};

        let ctx = Context::default();
        let id = Id::unique("returning-field");
        let mut text = String::from("ab");
        let mut frame = |shown: bool, events: Vec<Event>| {
            let mut state = None;
            let mut output = ctx.run_ui(
                RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    if shown {
                        ui.memory_mut(|mem| mem.request_focus(id));
                        let output = TextEdit::singleline(&mut text)
                            .id(id)
                            .cursor_at_end(true)
                            .show(ui);
                        state = Some(output.state);
                    }
                },
            );
            output.textures_delta.clear();
            (state, text.clone())
        };
        let preedit = Event::Ime(ImeEvent::Preedit {
            text: "にほ".to_owned(),
            active_range_chars: None,
        });
        let backspace = Event::Key {
            key: Key::Backspace,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };

        frame(true, vec![]);
        let (composing, _) = frame(true, vec![preedit]);
        assert_eq!(composing.expect("shown").preedit(), Some((2..4, "にほ")));
        frame(false, vec![]);
        let (back, text) = frame(true, vec![]);
        assert_eq!(back.expect("shown").preedit(), None);
        assert_eq!(text, "abにほ");
        assert_eq!(frame(true, vec![backspace]).1, "abに");
    }

    #[test]
    fn many_ime_receipts_are_compressed_to_one_bounded_chain() {
        const RECEIPTS: usize = 2_000;

        let mut state = TextEditState {
            ime_baseline: IMESurroundingText::from_text("", 0, 0, None),
            ime_baseline_generation: 7,
            ..Default::default()
        };

        let mut text = String::new();
        for _ in 0..RECEIPTS {
            let before = IMESurroundingText::from_text(&text, text.len(), text.len(), None);
            text.push('x');
            let after = IMESurroundingText::from_text(&text, text.len(), text.len(), None);
            assert!(state.note_ime_input_method_apply(3, before, after));
        }

        let chain = state
            .ime_cause_receipt_chain
            .as_ref()
            .expect("accepted receipts keep one compressed chain");
        assert_eq!(chain.count, RECEIPTS);
        assert_eq!(
            chain.last_after,
            IMESurroundingText::from_text(&text, text.len(), text.len(), None)
        );

        let current = IMESurroundingText::from_text(&text, text.len(), text.len(), None);
        assert_eq!(
            state.observe_ime_committed(3, 7, &current),
            ImeChangeCause::InputMethod
        );
        assert!(state.ime_cause_receipt_chain.is_none());
    }

    #[test]
    fn preedit_text_detects_out_of_band_buffer_mutation() {
        let mut purpose = TextEditCursorPurpose::ImeComposition {
            active_range: None,
            preedit_range: 2..4,
            preedit_text: "にほ".to_owned(),
        };
        assert!(purpose.preedit_matches("abにほ"));
        assert!(!purpose.preedit_matches("00abに"));

        // A valid IME edit at the same character range refreshes the remembered text.
        purpose.refresh_preedit_text("xyにほz");
        assert!(purpose.preedit_matches("xyにほz"));
    }
}
