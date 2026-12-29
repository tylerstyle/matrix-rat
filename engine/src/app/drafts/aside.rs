//! A draft that waits while something else is in the message box: behind a `/command`, as the caption
//! of an `/upload`, or behind a message that is being changed. It comes back once that is sent, done
//! or given up, and is stored all the time, so that nothing of it is lost if the app ends before.

use super::above;
use crate::action::Pane;
use crate::app::attach::Scope;
use crate::app::{App, ComposeMode};

/// A saved draft and its mention marks kept aside while a `/command` stays in the
/// composer.
#[derive(Clone, Default)]
pub(super) struct AsideDraft {
    pub(super) text: String,
    marks: Vec<crate::complete::MentionMark>,
}

/// Whether `text` is a slash command (excluding `//...`, which sends a literal `/`) and
/// nothing else: not one with a text below it.
pub(in crate::app) fn is_slash_command(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with('/')
        && !trimmed.starts_with("//")
        && !crate::upload::has_text_below(trimmed)
}

/// Whether `text` starts with `/` (either a slash command or a `//` literal-slash escape,
/// both of which only work at the start of the message and keep any aside draft aside
/// until sent or cancelled).
pub(in crate::app) fn starts_with_slash(text: &str) -> bool {
    text.trim_start().starts_with('/')
}

impl App {
    /// The draft that waits in `scope` until the command written there is done, whatever is
    /// in the message box by now: what is aside for it, with the caption of an `/upload`
    /// below. Empty if there is none.
    fn waits_in(&self, scope: &Scope) -> String {
        let aside = self.drafts.aside.get(scope);
        let aside = aside.map_or("", |aside| aside.text.as_str());
        above(aside, self.attach.stashed(scope))
    }

    /// `text`, the unsent text of `scope`, as it is to be stored: below what waits there,
    /// which is never dropped. A command alone is no draft beside that (and an `/upload` is
    /// none in any case); one with a text below it is. Also for a conversation that is not
    /// the open one: what waits stays with it.
    pub(in crate::app) fn with_waiting(&self, scope: &Scope, text: &str) -> String {
        let waits = self.waits_in(scope);
        let alone = !waits.trim().is_empty() && is_slash_command(text);
        if alone
            || crate::upload::command_argument(text).is_some()
            || text.trim().is_empty()
            || text.trim() == waits.trim()
        {
            waits
        } else {
            above(&waits, text)
        }
    }

    /// Puts `text` (with its `marks`) aside in `scope`, where a command is being written,
    /// above what is aside there already (it was written first).
    pub(in crate::app) fn put_aside_above(
        &mut self,
        scope: &Scope,
        text: &str,
        mut marks: Vec<crate::complete::MentionMark>,
    ) {
        let aside = self.drafts.aside.entry(scope.clone()).or_default();
        if aside.text.trim().is_empty() {
            *aside = AsideDraft {
                text: text.to_owned(),
                marks,
            };
        } else if aside.text.trim() != text.trim() {
            crate::complete::anchor_marks_in_segment(&aside.text, &mut aside.marks, text.len() + 2);
            crate::complete::anchor_marks_in_segment(text, &mut marks, 0);
            marks.append(&mut aside.marks);
            aside.marks = marks;
            aside.text = format!("{text}\n\n{}", aside.text);
        }
    }

    /// The same below what is aside there: it was written later.
    fn put_aside_below(
        &mut self,
        scope: Scope,
        text: String,
        mut marks: Vec<crate::complete::MentionMark>,
    ) {
        let aside = self.drafts.aside.entry(scope).or_default();
        if aside.text.trim().is_empty() {
            *aside = AsideDraft { text, marks };
        } else if aside.text.trim() != text.trim() {
            crate::complete::anchor_marks_in_segment(&text, &mut marks, aside.text.len() + 2);
            crate::complete::anchor_marks_in_segment(&aside.text, &mut aside.marks, 0);
            aside.marks.append(&mut marks);
            aside.text = format!("{}\n\n{text}", aside.text);
        }
    }

    /// The caption that waits in the open conversation for an `/upload` waits like any other
    /// draft from now on: the command is another one, or none.
    fn put_caption_aside(&mut self) {
        if let Some(scope) = self.attach_scope() {
            let caption = self.attach.take_stashed(&scope);
            if !caption.trim().is_empty() {
                self.put_aside_below(scope, caption, Vec::new());
            }
        }
    }

    /// A text is about to go below what is being written in the open conversation. If that is
    /// a command, the draft that waits for it comes above it: all is one text from now on,
    /// and stored as one.
    pub(super) fn end_command(&mut self) {
        let Some(scope) = self.attach_scope() else {
            return;
        };
        let editing = matches!(self.compose_mode, ComposeMode::Edit(_));
        let front = match editing {
            true => self.edit_stash.clone().unwrap_or_default(),
            false => self.composer.text().to_owned(),
        };
        let caption = self.attach.take_stashed(&scope);
        if !editing {
            if !caption.trim().is_empty() {
                self.merge_draft_with_marks(&caption, Vec::new());
            }
            self.restore_aside_draft();
            return;
        }
        let mut aside = self.drafts.aside.remove(&scope).unwrap_or_default();
        let upper = above(&aside.text, &caption);
        if upper.trim().is_empty() {
            return;
        }
        self.anchor_edit_stash_marks(&front, upper.len() + 2);
        crate::complete::anchor_marks_in_segment(&aside.text, &mut aside.marks, 0);
        self.add_edit_stash_marks(aside.marks);
        self.edit_stash = Some(above(&upper, &front));
    }

    /// Whether a text that comes back to `scope`, where `front` is being written, waits for
    /// that: it is a command. With a text below it ([`Self::go_on_in_chat`]) it is a draft
    /// like any other, unless a draft is aside for it: then the user goes on writing it.
    pub(in crate::app) fn waits_for(&self, scope: &Scope, front: &str) -> bool {
        starts_with_slash(front)
            && (!crate::upload::has_text_below(front)
                || front.trim_start().starts_with("//")
                || self.drafts.aside.contains_key(scope))
    }

    /// Whether a draft is kept aside in `scope` for a command.
    pub(in crate::app) fn has_aside(&self, scope: &Scope) -> bool {
        self.drafts.aside.contains_key(scope)
    }

    /// Whether a text that comes back to `scope`, where `front` is being written, joins the
    /// caption that waits there for an `/upload` command. If a draft is aside there it goes
    /// above that: what is aside comes back above the caption.
    pub(in crate::app) fn takes_caption(&self, scope: &Scope, front: &str) -> bool {
        crate::upload::command_argument(front).is_some() && !self.drafts.aside.contains_key(scope)
    }

    /// Whether `text` is what waits first for a command in `scope`.
    pub(super) fn waits_behind(&self, scope: &Scope, text: &str) -> bool {
        let aside = self.drafts.aside.get(scope);
        aside.is_some_and(|aside| aside.text.starts_with(text))
            || self.attach.stashed(scope).starts_with(text)
    }

    /// Puts `text` that came back to the open conversation while an edit is under way
    /// where the draft the edit put aside waits, above it, as a stored draft goes
    /// there: the edit's text in the composer is not touched, and ending the edit brings
    /// both back. Behind an `/upload` command it joins the waiting caption, behind
    /// another command it is kept aside with what is kept there already.
    pub(in crate::app) fn merge_into_edit_stash(&mut self, scope: &Scope, text: &str) {
        let stash = self.edit_stash.clone().unwrap_or_default();
        if stash.trim().is_empty() {
            if self.has_aside(scope) {
                // (A command was deleted: what was aside for it is below.)
                self.put_aside_above(scope, text, Vec::new());
            } else {
                self.edit_stash = Some(text.to_owned());
            }
            return;
        }
        if stash.trim() == text.trim() {
            // It is there already.
            return;
        }
        if self.takes_caption(scope, &stash) {
            self.attach
                .merge_stashed_draft(scope.clone(), text.to_owned());
        } else if self.waits_for(scope, &stash) {
            self.put_aside_above(scope, text, Vec::new());
        } else {
            self.anchor_edit_stash_marks(&stash, text.len() + 2);
            self.edit_stash = Some(format!("{text}\n\n{stash}"));
        }
    }

    /// Puts a saved draft (and its marks) kept aside for a carried `/command` back into
    /// the composer: directly if the composer is empty, or merged above any plain text.
    pub(in crate::app) fn restore_aside_draft(&mut self) -> bool {
        let Some(scope) = self.attach_scope() else {
            return false;
        };
        let Some(aside) = self.drafts.aside.remove(&scope) else {
            return false;
        };
        // Put back, not typed: no typing notice for it.
        self.typing_from = None;
        if self.composer.text().trim().is_empty() {
            self.composer.set_text(&aside.text);
            self.complete.marks = aside.marks;
            self.complete.close_popup();
            self.sync_completion();
        } else {
            self.merge_draft_with_marks(&aside.text, aside.marks);
        }
        true
    }

    /// Once a carried `/command` is edited into plain text, puts the draft that waits for it
    /// back into the composer right away, above that, so that it is seen, and leaving,
    /// quitting or sending can never lose it. So with a text below an `/upload`, which is not
    /// run then. Another command takes such a text with it, and one starting with `//` works
    /// only at the start: there the draft stays aside (and `draft_text` has both). Nor does it
    /// come into an emptied composer, where the next Backspace would take it away again.
    pub(in crate::app) fn reclaim_aside_if_plain(&mut self) {
        if matches!(self.compose_mode, ComposeMode::Edit(_)) {
            return;
        }
        if crate::upload::command_argument(self.composer.text()).is_none() {
            self.put_caption_aside();
        }
        let text = self.composer.text();
        let command = starts_with_slash(text) && !crate::upload::is_command_with_text_below(text);
        if !text.trim().is_empty() && !command {
            self.restore_aside_draft();
        }
    }

    /// Esc in the composer: gives up a carried `/command` and restores the aside draft.
    /// A `//` escape is a real message, not a command, so Esc leaves it alone.
    pub(in crate::app) fn restore_aside_draft_on_cancel(&mut self) -> bool {
        let text = self.composer.text();
        if !is_slash_command(text) && !text.trim().is_empty() {
            return false;
        }
        if !self
            .attach_scope()
            .as_ref()
            .is_some_and(|scope| self.drafts.aside.contains_key(scope))
        {
            return false;
        }
        self.composer.set_text("");
        self.clear_completion_marks();
        self.restore_aside_draft()
    }

    /// Stashes any non-empty composer draft (and its marks) into `self.drafts.aside`,
    /// sets the composer to `prefix`, focuses `Pane::Composer`, and syncs completion.
    pub(in crate::app) fn stash_draft_for_command(&mut self, prefix: &str) {
        self.put_caption_aside();
        let text = self.composer.text();
        if !text.trim().is_empty()
            && let Some(scope) = self.attach_scope()
        {
            if is_slash_command(text) && self.drafts.aside.contains_key(&scope) {
                self.clear_completion_marks();
            } else {
                let text = self.composer.take();
                let marks = std::mem::take(&mut self.complete.marks);
                self.put_aside_below(scope, text, marks);
            }
        } else {
            self.clear_completion_marks();
        }
        self.composer.set_text(prefix);
        self.set_focus(Pane::Composer);
        self.sync_completion();
    }
}

#[cfg(test)]
mod tests;
