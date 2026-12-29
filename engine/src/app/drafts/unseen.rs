//! A stored draft that came into the message box by itself, until the user has had a look at it. If
//! they press Enter before that, only what they wrote themselves goes out ([`App::hold_unseen_draft`]):
//! nobody sends an old text by accident.

use super::aside::{AsideDraft, is_slash_command};
use super::{Drafts, above};
use crate::action::Action;
use crate::app::attach::Scope;
use crate::app::typed::Input;
use crate::app::{App, ComposeMode};
use crate::keymap::Context;
use crate::time::Instant;

/// A stored draft that came into the open conversation by itself.
pub(super) struct Unseen {
    pub(super) scope: Scope,
    pub(super) text: String,
    /// So much of it, from the top, is what the store held as this session began. The rest,
    /// or all of it, comes from elsewhere: the drafts file, or what the user wrote before.
    pub(super) stored: usize,
    /// Since when it is in the composer, for the user to see. `None` while it is behind a
    /// command or an edit.
    pub(super) shown: Option<Instant>,
    /// It is a reply that was being written, and what is below it was begun elsewhere
    /// ([`App::go_on_in_chat`]): that does not go as the reply in its place.
    pub(super) reply: bool,
}

impl Unseen {
    /// What is unseen in `scope` after `text` came above what was (`below`). `stored`: so many
    /// bytes of it are the store's; `None` for a text of the user's own, which is unseen only
    /// above something that is. A text that was there already was not `put_in` once more: what
    /// was unseen still is, and no more than that.
    fn with_above(
        below: Option<Self>,
        scope: &Scope,
        text: &str,
        put_in: bool,
        stored: Option<usize>,
    ) -> Option<Self> {
        if !put_in || (stored.is_none() && below.is_none()) {
            return below;
        }
        let (below, reply) = below.map(|it| (it.text, it.reply)).unwrap_or_default();
        Some(Self {
            scope: scope.clone(),
            text: above(text, &below),
            stored: stored.unwrap_or_default(),
            shown: None,
            reply,
        })
    }
}

/// What Enter does with a stored draft that has just come ([`App::hold_unseen_draft`]).
pub(in crate::app) enum Hold {
    /// There is none: what is in the composer goes.
    Nothing,
    /// It was put aside: what the user wrote goes alone.
    Draft(Box<BeforeEnter>),
    /// Nothing goes: there is only the draft, or files whose caption it would be, or it is
    /// what the reply under way says.
    Enter,
}

/// The composer as it was before a stored draft was put aside for Enter.
pub(in crate::app) struct BeforeEnter {
    scope: Scope,
    text: String,
    cursor: usize,
    marks: Vec<crate::complete::MentionMark>,
    aside: Option<AsideDraft>,
}

impl Drafts {
    /// Since when the user could have seen the stored draft that came by itself, and when they
    /// last typed in the shell's own field.
    #[cfg(test)]
    pub(in crate::app) fn unseen_shown_and_edited(&mut self) -> impl Iterator<Item = &mut Instant> {
        let shown = self.unseen.as_mut().and_then(|it| it.shown.as_mut());
        shown.into_iter().chain(self.edited.as_mut())
    }
}

impl App {
    /// Puts `text` (with its `marks`) back in the open conversation `scope`
    /// ([`Self::put_back_open`]). What came just before, and that it goes right above, was
    /// not seen yet, and is no more now; nor is `text`, if it is `new` to the user. (A text of
    /// their own that comes back above nothing unseen goes with what is below it.)
    pub(super) fn put_unseen_above(
        &mut self,
        scope: &Scope,
        text: &str,
        marks: Vec<crate::complete::MentionMark>,
        new: bool,
    ) {
        let front = match (&self.compose_mode, &self.edit_stash) {
            (ComposeMode::Edit(_), Some(stash)) => stash,
            _ => self.composer.text(),
        };
        // (Behind a command it goes above what waits there, not above the command.)
        let behind = self.takes_caption(scope, front) || self.waits_for(scope, front);
        let below = self.drafts.unseen.take();
        let below = below.filter(|unseen| unseen.scope == *scope);
        let below = below.filter(|unseen| match behind {
            true => self.waits_behind(scope, &unseen.text),
            false => self.draft_text(scope).starts_with(&unseen.text),
        });
        let before = self.draft_text(scope);
        self.put_back_open(scope, text, marks);
        let put_in = self.draft_text(scope) != before;
        self.drafts.unseen = Unseen::with_above(below, scope, text, put_in, new.then_some(0));
        self.note_unseen_draft();
    }

    /// Before an input is dealt with: whether the user has seen by now the stored draft that
    /// came into the composer by itself.
    pub(in crate::app) fn look_at_unseen_draft(&mut self, input: Input) {
        self.note_unseen_draft();
        if let Some(Unseen {
            shown: Some(shown), ..
        }) = self.drafts.unseen
            && self.has_looked(shown, input)
        {
            self.drafts.unseen = None;
        }
    }

    /// Notes since when the stored draft that came by itself is in the composer. Once its
    /// conversation was left it is a draft like any other, seen when that is opened again;
    /// unless it waits for a command there.
    pub(super) fn note_unseen_draft(&mut self) {
        if self.drafts.unseen.is_none() && self.drafts.unseen_elsewhere.is_empty() {
            return;
        }
        let open = self.draft_scope();
        let left = self.drafts.unseen.as_ref();
        if left.is_some_and(|unseen| open.as_ref() != Some(&unseen.scope))
            && let Some(unseen) = self.drafts.unseen.take()
            && self.waits_behind(&unseen.scope, &unseen.text)
        {
            self.drafts
                .unseen_elsewhere
                .insert(unseen.scope.clone(), unseen);
        }
        if self.drafts.unseen.is_none()
            && let Some(open) = &open
        {
            self.drafts.unseen = self.drafts.unseen_elsewhere.remove(open);
        }
        let there = self.unseen_draft_in_composer().is_some();
        let behind = matches!(self.compose_mode, ComposeMode::Edit(_))
            || matches!(&self.drafts.unseen, Some(it) if self.waits_behind(&it.scope, &it.text));
        if !there && !behind {
            // The user has changed it. (What they write next may begin with the same words.)
            self.drafts.unseen = None;
        }
        if let Some(unseen) = &mut self.drafts.unseen {
            unseen.shown = there.then(|| unseen.shown.unwrap_or_else(Instant::now));
        }
    }

    /// Puts `text` into `scope`, which is not the open conversation
    /// ([`Self::put_back_waiting`]), and returns the draft there. It came by itself: if it
    /// waits for a command there, opening that does not show it. `stored`: so many bytes of it
    /// are the store's; `None` for a text of the user's own that comes back, which is unseen
    /// only above something that is.
    pub(super) fn put_unseen_elsewhere(
        &mut self,
        scope: &Scope,
        text: &str,
        stored: Option<usize>,
    ) -> String {
        // (The conversation may have been left just now.)
        self.note_unseen_draft();
        let before = self.waiting_draft(scope).unwrap_or_default();
        let now = self.put_back_waiting(scope.0.clone(), scope.1.clone(), text);
        let below = self.drafts.unseen_elsewhere.remove(scope);
        let unseen = Unseen::with_above(below, scope, text, now != before, stored);
        if let Some(unseen) = unseen
            && self.waits_behind(scope, &unseen.text)
        {
            self.drafts.unseen_elsewhere.insert(scope.clone(), unseen);
        }
        now
    }

    /// The stored draft that came into the composer by itself, if the user has not had a
    /// look at it yet ([`Self::look_at_unseen_draft`]). `None` while it is behind a command
    /// or an edit, and once it was changed.
    pub(in crate::app) fn unseen_draft_in_composer(&self) -> Option<&str> {
        let Unseen { scope, text, .. } = self.drafts.unseen.as_ref()?;
        let there = self.draft_scope().as_ref() == Some(scope)
            && !matches!(self.compose_mode, ComposeMode::Edit(_))
            && self.composer.text().starts_with(text);
        there.then_some(text)
    }

    /// The same draft where it waits for an `/upload` command that is in the composer: so much
    /// of what waits, from the top.
    pub(in crate::app) fn unseen_draft_in_caption(&self) -> Option<&str> {
        let Unseen { scope, text, .. } = self.drafts.unseen.as_ref()?;
        let there = self.draft_scope().as_ref() == Some(scope)
            && !matches!(self.compose_mode, ComposeMode::Edit(_))
            && self.takes_caption(scope, self.composer.text())
            && self.attach.stashed(scope).starts_with(text);
        there.then_some(text)
    }

    /// Nothing went out, as the user may not have seen all of it: once more, please. On a
    /// phone it is the button beside the message box that sends (Enter there may begin a line),
    /// else the key that is bound to it, where one is.
    pub(in crate::app) fn ask_to_send_again(&mut self, what: &str) {
        let key = self.keymap.label_in(Context::Composer, Action::Send);
        let press = match (self.key_bar, key) {
            (true, _) => format!("Tap {} again", crate::ui::composer::SEND_GLYPH),
            (false, Some(key)) => format!("Press {key} again"),
            (false, None) => "Once more".to_owned(),
        };
        self.show_toast(format!("{press} to send {what}"));
        self.notice_asks_again();
    }

    /// Enter: a stored draft that came into the composer while the user typed goes out only
    /// once they had a look at it ([`Self::look_at_unseen_draft`]). Until then what they
    /// wrote below it goes alone, and the draft is back in the composer after that, as
    /// after a command.
    pub(in crate::app) fn hold_unseen_draft(&mut self) -> Hold {
        let Some(scope) = self.draft_scope() else {
            return Hold::Nothing;
        };
        let Some(draft) = self.unseen_draft_in_composer().map(str::to_owned) else {
            return Hold::Nothing;
        };
        let text = self.composer.text().to_owned();
        if !self.attachments().is_empty() {
            self.ask_to_send_again("the files");
            return Hold::Enter;
        }
        if text[draft.len()..].trim().is_empty() {
            return Hold::Enter;
        }
        let reply = self.drafts.unseen.as_ref().is_some_and(|it| it.reply);
        if reply && matches!(self.compose_mode, ComposeMode::Reply(_)) {
            self.ask_to_send_again("the reply");
            return Hold::Enter;
        }
        let before = Box::new(BeforeEnter {
            scope: scope.clone(),
            text,
            cursor: self.composer.cursor(),
            marks: self.complete.marks.clone(),
            aside: self.drafts.aside.get(&scope).cloned(),
        });
        let marks = self.take_top_of_composer(draft.len());
        self.put_aside_above(&scope, &draft, marks);
        Hold::Draft(before)
    }

    /// Takes the stored draft at the top of the composer, `len` bytes long, out of it: what
    /// the user wrote below it is left, with the cursor where it was in that. Returns the
    /// marks of the draft's mentions.
    pub(super) fn take_top_of_composer(&mut self, len: usize) -> Vec<crate::complete::MentionMark> {
        let text = self.composer.text().to_owned();
        let written = text.get(len..).unwrap_or_default();
        let written = written.strip_prefix("\n\n").unwrap_or(written);
        let above = text.len() - written.len();
        let cursor = self.composer.cursor().saturating_sub(above);
        self.composer.set_text_with_cursor(written, cursor);
        let marks = self.take_marks_of_unseen(len);
        for mark in &mut self.complete.marks {
            mark.at = mark.at.and_then(|at| at.checked_sub(above));
        }
        marks
    }

    /// Takes the marks of the mentions that stand in the stored draft at the top of the
    /// composer, `len` bytes long: they stay with it, wherever it goes. Those of what the
    /// user wrote below it are left.
    pub(in crate::app) fn take_marks_of_unseen(
        &mut self,
        len: usize,
    ) -> Vec<crate::complete::MentionMark> {
        let marks = std::mem::take(&mut self.complete.marks);
        let (of_draft, written) = marks
            .into_iter()
            .partition(|mark| mark.at.is_some_and(|at| at < len));
        self.complete.marks = written;
        of_draft
    }

    /// After Enter ([`Self::hold_unseen_draft`]): the message could not go, and the user was
    /// told why. All is as it was before, and nothing more is said. (A command that
    /// could not be run stays alone in the composer, to be put right.)
    pub(in crate::app) fn undo_hold(&mut self, before: BeforeEnter) {
        let text = self.composer.text();
        // Whatever was sent or run has brought back what was kept aside for it.
        if self.draft_scope().as_ref() != Some(&before.scope)
            || !self.drafts.aside.contains_key(&before.scope)
            || text.is_empty()
            || is_slash_command(text)
        {
            return;
        }
        match before.aside {
            Some(aside) => self.drafts.aside.insert(before.scope, aside),
            None => self.drafts.aside.remove(&before.scope),
        };
        self.composer
            .set_text_with_cursor(&before.text, before.cursor);
        self.complete.marks = before.marks;
        self.sync_completion();
    }
}
