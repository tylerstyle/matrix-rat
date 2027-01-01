//! The store tells the draft of a conversation that was opened. That may take a moment, and the user
//! may have written something there by then: what is stored goes above it, and neither is lost. While
//! the user types it waits for a pause, since a text put above just then disturbs a phone's keyboard.
//!
//! What Enter does with a draft that came like this is in `unseen.rs`.

use std::time::Duration;

use super::Drafts;
use crate::app::attach::Scope;
use crate::app::{App, ComposeMode};
use crate::matrix::below_stored;
use crate::time::Instant;

/// So long after the last change in the shell's own text field
/// ([`InputEvent::Edit`](crate::input::InputEvent::Edit)) a stored draft stays away from what is
/// written there ([`App::draft_told`]). A phone's keyboard corrects a word by its place in the
/// text, which it knows from a moment before: a text put above just then would be written over.
/// Longer than anybody pauses between two keys, and shorter than [`super::IDLE`].
const TYPING_PAUSE: Duration = Duration::from_millis(700);

impl Drafts {
    /// The composer's text was changed in the shell's own field.
    pub(in crate::app) fn edited_now(&mut self) {
        self.edited = Some(Instant::now());
    }
}

impl App {
    /// Prepends `draft` (with `draft_marks`) above the current composer text, preserving
    /// cursor position, anchoring each segment's marks strictly inside its own text, and
    /// explaining via a toast.
    pub(super) fn merge_draft_with_marks(
        &mut self,
        draft: &str,
        mut draft_marks: Vec<crate::complete::MentionMark>,
    ) {
        if draft.is_empty() {
            return;
        }
        if self.composer.text().trim() == draft.trim() {
            if self.complete.marks.is_empty() && !draft_marks.is_empty() {
                crate::complete::anchor_marks_in_segment(self.composer.text(), &mut draft_marks, 0);
                self.complete.marks = draft_marks;
            }
            return;
        }
        let typed = self.composer.text().to_owned();
        let old_cursor = self.composer.cursor();
        let offset = draft.len() + 2;
        let mut typed_marks = std::mem::take(&mut self.complete.marks);
        crate::complete::anchor_marks_in_segment(&typed, &mut typed_marks, offset);
        crate::complete::anchor_marks_in_segment(draft, &mut draft_marks, 0);
        draft_marks.extend(typed_marks);
        self.complete.marks = draft_marks;
        self.complete.close_popup();
        self.composer
            .set_text_with_cursor(&format!("{draft}\n\n{typed}"), offset + old_cursor);
        self.sync_completion();
        self.show_toast("Restored saved draft above your text");
    }

    /// Puts the saved `draft` of `scope`, the open conversation, where its draft is: into
    /// the composer, above what was typed meanwhile, or behind the edit or the command that
    /// is under way there, which it comes back after. The user has not seen it yet
    /// ([`Self::hold_unseen_draft`]).
    pub(in crate::app) fn merge_saved_draft(
        &mut self,
        scope: &Scope,
        draft: &str,
        restore_room_marks: bool,
    ) {
        if draft.trim().is_empty() {
            return;
        }
        let draft_marks = if restore_room_marks {
            self.take_room_marks(&scope.0)
        } else {
            Vec::new()
        };
        let editing = matches!(self.compose_mode, ComposeMode::Edit(_));
        let front = match editing {
            true => self.edit_stash.as_deref().unwrap_or_default(),
            false => self.composer.text(),
        };
        if front.trim() == draft.trim() {
            if !editing && self.complete.marks.is_empty() && !draft_marks.is_empty() {
                let mut marks = draft_marks;
                crate::complete::anchor_marks_in_segment(self.composer.text(), &mut marks, 0);
                self.complete.marks = marks;
            }
            return;
        }
        let said = if front.trim().is_empty() {
            None
        } else if self.takes_caption(scope, front) && !self.attach.stashed(scope).trim().is_empty()
        {
            Some("Saved draft added to the waiting caption")
        } else if self.waits_for(scope, front) {
            Some("Saved draft kept aside while you finish the command")
        } else {
            Some("Restored saved draft above your text")
        };
        self.put_unseen_above(scope, draft, draft_marks, true);
        if let Some(said) = said {
            self.show_toast(said);
        }
    }

    /// The store has got drafts for `places` that nobody knows of, before the session that begins
    /// with it says anything ([`MatrixEvent::DraftsCameBack`]). What it told before is not all it
    /// has there any more: it tells again, and until then whatever is written goes below it.
    /// (None: nobody knows where, so it is as with a new store.) By a `note` that the app has
    /// heard, a worker that began anew only says the same once more. The store has got nothing
    /// since: were it told anew, a draft that the user has just sent or deleted would be back, and
    /// one they have written on would be there twice.
    ///
    /// [`MatrixEvent::DraftsCameBack`]: crate::matrix::MatrixEvent::DraftsCameBack
    pub(in crate::app) fn on_drafts_came_back(
        &mut self,
        places: Option<Vec<Scope>>,
        note: Option<u64>,
    ) {
        let Some(places) = places else {
            self.drafts.told.clear();
            self.offline_drafts.drafts_came_back_somewhere();
            return;
        };
        // (What no note names is news, and that of an older one stays heard.)
        if note.is_some() && std::mem::replace(&mut self.offline_drafts.note_heard, note) == note {
            return;
        }
        for scope in &places {
            self.drafts.told.remove(scope);
        }
        self.offline_drafts.drafts_came_back(places);
    }

    /// The worker tells the stored draft of `scope`. While the user types there in the shell's
    /// own field it waits for a pause ([`TYPING_PAUSE`]). For the app it is on its way until
    /// then: what is stored meanwhile goes below it, as whenever it comes late.
    pub(in crate::app) fn draft_told(&mut self, scope: Scope, text: String) {
        if self.types_in(&scope) {
            self.drafts.late.push((scope, text));
        } else {
            self.on_stored_draft(scope.0, scope.1, text);
        }
    }

    /// Whether the user is typing in `scope` just now, in the shell's own field. (Into an
    /// empty composer anything may come.)
    fn types_in(&self, scope: &Scope) -> bool {
        let edited = self.drafts.edited;
        edited.is_some_and(|at| at.elapsed() < TYPING_PAUSE)
            && self.draft_scope().as_ref() == Some(scope)
            && !self.composer.text().is_empty()
    }

    /// Every tick: the stored drafts that waited for a pause in the typing, once that is there.
    pub(in crate::app) fn hear_late_drafts(&mut self) {
        for (scope, text) in std::mem::take(&mut self.drafts.late) {
            // (Waits on, if the user still types.)
            self.draft_told(scope, text);
        }
    }

    /// The session or its worker ends: the stored drafts that waited come first, typing or
    /// not. Afterwards nobody could tell what was written below them.
    pub(in crate::app) fn hear_all_late_drafts(&mut self) {
        self.drafts.edited = None;
        self.hear_late_drafts();
    }

    /// The worker reports the draft the store holds for a room or thread that was
    /// opened for the first time. The user has not seen it yet, so whatever they did there
    /// meanwhile it is not lost: it goes above what is written there now, into the empty
    /// composer after a message was sent or a text deleted, or behind an edit or a command
    /// that is under way ([`Self::merge_saved_draft`]). In a conversation that was left it
    /// waits, above what waits there.
    pub(in crate::app) fn on_stored_draft(
        &mut self,
        room_id: String,
        thread: Option<String>,
        text: String,
    ) {
        self.note_draft();
        // The room is gone; should it come back, its draft is told again.
        if !self.has_drafts_of(&room_id) {
            return;
        }
        let scope = (room_id, thread);
        if !self.drafts.told.insert(scope.clone()) {
            return;
        }
        // (A tick, which may bring it, draws nothing by itself.)
        self.dirty = true;
        // What was written since the conversation was opened went below it into the store.
        // Where the worker was restarted since, that is what it read.
        let written = self.drafts.stored.remove(&scope).unwrap_or_default();
        let unseen: &str = match text.strip_suffix(written.as_str()) {
            Some("") => "",
            Some(above) if !written.is_empty() => above.strip_suffix("\n\n").unwrap_or(&text),
            _ => &text,
        };
        // (What an older session of this run was given at its end is in there, too, and is not
        // from before.)
        if self.offline_drafts.file_due.is_some() && !self.offline_drafts.is_new(&scope) {
            self.offline_drafts
                .first_told
                .entry(scope.clone())
                .or_insert_with(|| unseen.to_owned());
        }
        let open = self.draft_scope().as_ref() == Some(&scope);
        let here = match open {
            true => self.draft_text(&scope),
            false => self.waiting_draft(&scope).unwrap_or_default(),
        };
        let owner = self.user_id.as_deref();
        self.offline_drafts
            .told_by_new_store(owner, &scope, unseen, &here);
        self.drafts
            .stored
            .insert(scope.clone(), below_stored(&text, &written));
        if open {
            self.merge_saved_draft(&scope, unseen, false);
            if let Some(came) = &mut self.drafts.unseen
                && came.scope == scope
                && came.text.starts_with(unseen)
            {
                came.stored = unseen.len();
            }
        } else if !unseen.trim().is_empty()
            && self
                .waiting_draft(&scope)
                .is_none_or(|waiting| waiting.trim() != unseen.trim())
        {
            self.put_unseen_elsewhere(&scope, unseen, Some(unseen.len()));
        }
        let now = match open {
            true => self.draft_text(&scope),
            false => self.waiting_draft(&scope).unwrap_or_default(),
        };
        let kept = self.drafts.to_store(&scope, now.clone());
        let differs = self.is_kept_otherwise(&scope, &kept, false);
        if open {
            self.drafts.seen = Some((scope, now));
            // Stored in its time (`due.rs`).
            if differs {
                self.drafts.touched = true;
                self.drafts.changed_now();
            }
        } else if differs {
            self.write_draft_of(scope, now);
        }
    }
}

#[cfg(test)]
mod tests;
