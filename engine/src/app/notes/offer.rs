//! What can be done with a message: transcribe or translate it, stop that, show or hide the note
//! that is there, or nothing, and then why ([`App::note_offer`]). The key, the button on the
//! message, the menu and the palette all ask here, so they always agree.
//!
//! Also what a note was made from. A note is only shown as long as its message still says the same
//! ([`App::note_current`]).

use crate::app::App;
use crate::model::{Message, MsgKind, SendState};
use crate::notes::{self, NoteKind, NoteState};
use crate::palette::{NoteCaps, NoteOffer};

/// The text of `message` that can be translated: what it says now (an edit's new
/// text), or the caption of a picture or file. `None` for a deleted message, one that
/// could not be decrypted, and anything without text of its own.
fn own_text(message: &Message) -> Option<String> {
    if !matches!(
        message.kind,
        MsgKind::Text | MsgKind::Emote | MsgKind::Notice
    ) || message.poll.is_some()
    {
        return None;
    }
    let text = if let Some(file) = &message.file {
        // As `matrix::convert` writes it: the file's line, its waveform's where it
        // has one, then the caption.
        let bars = file
            .audio
            .as_ref()
            .map(|meta| crate::audio::bars(&meta.waveform))
            .filter(|bars| !bars.is_empty());
        let mut lines = message.body.lines().skip(1).peekable();
        if bars.is_some() && lines.peek().copied() == bars.as_deref() {
            lines.next();
        }
        lines.collect::<Vec<_>>().join("\n")
    } else if let Some(image) = &message.image {
        image.caption.clone().unwrap_or_default()
    } else {
        message.body.clone()
    };
    (!crate::text::is_blank(&text)).then_some(text)
}

impl App {
    /// The text a translation of `message` would be made from: its own, or, for a
    /// voice or audio message without a caption, its transcript.
    pub(super) fn translatable(&self, message: &Message) -> Option<String> {
        own_text(message).or_else(|| {
            let event = message.event_id().filter(|_| message.is_sound())?;
            match &self.notes.notes.get(event, NoteKind::Transcript)?.state {
                NoteState::Done(text) => Some(text.clone()),
                NoteState::Running | NoteState::Failed(_) => None,
            }
        })
    }

    /// What a note of `kind` under `message` is made from (see `notes::source`): the
    /// sound, or the text and the language. `None`: there is nothing to make one from.
    pub(super) fn note_source(&self, message: &Message, kind: NoteKind) -> Option<u64> {
        match kind {
            NoteKind::Transcript => message
                .file
                .as_ref()
                .filter(|_| message.is_sound())
                .map(|file| notes::source(&[&file.key])),
            NoteKind::Translation => {
                let text = self.translatable(message)?;
                let language = notes::language(&self.notes.translate_language);
                Some(notes::source(&[&text, &language]))
            }
        }
    }

    /// Whether `note` is what its message says now: not the translation of a text
    /// that was edited since or into another language than the one set, and nothing
    /// under a deleted message. A stale note is as good as none: it is not drawn, and
    /// the action makes it anew.
    pub(crate) fn note_current(
        &self,
        message: &Message,
        kind: NoteKind,
        note: &notes::Note,
    ) -> bool {
        if message.kind == MsgKind::Redacted {
            return false;
        }
        match note.state {
            NoteState::Running => true,
            NoteState::Done(_) | NoteState::Failed(_) => self
                .note_source(message, kind)
                .is_some_and(|source| note.is_of(source)),
        }
    }

    /// What the action of `kind` would do with `message` now.
    pub(crate) fn note_offer(&self, message: &Message, kind: NoteKind) -> NoteOffer {
        let action = match kind {
            NoteKind::Transcript => crate::action::Action::Transcribe,
            NoteKind::Translation => crate::action::Action::Translate,
        };
        if !action.available_on(self.platform) {
            return NoteOffer::NotThis;
        }
        let Some(event) = message.event_id() else {
            return NoteOffer::NotThis;
        };
        if message.state != SendState::Sent {
            return NoteOffer::NotThis;
        }
        let note = self
            .notes
            .notes
            .get(event, kind)
            .filter(|note| self.note_current(message, kind, note));
        match note.map(|note| (&note.state, note.hidden)) {
            Some((NoteState::Running, _)) => NoteOffer::Stop,
            Some((NoteState::Done(_), true)) => NoteOffer::Show,
            Some((NoteState::Done(_), false)) => NoteOffer::Hide,
            Some((NoteState::Failed(_), _)) | None => self.note_run(message, kind),
        }
    }

    /// Whether a note of `kind` could be made for `message` now: `Run`, or why not.
    pub(super) fn note_run(&self, message: &Message, kind: NoteKind) -> NoteOffer {
        if message.kind == MsgKind::Redacted {
            return NoteOffer::NotThis;
        }
        match kind {
            NoteKind::Transcript if !message.is_sound() => NoteOffer::NotThis,
            NoteKind::Transcript => match &self.notes.transcriber {
                Ok(_) if !self.is_demo() => NoteOffer::Run,
                Ok(_) => NoteOffer::NotThis,
                Err(why) => NoteOffer::Unavailable(why.message()),
            },
            NoteKind::Translation if self.translatable(message).is_none() => NoteOffer::NotThis,
            NoteKind::Translation => match &self.notes.translator {
                Ok(_) => NoteOffer::Run,
                Err(why) => NoteOffer::Unavailable(why.message()),
            },
        }
    }

    /// What the two actions would do with the selected message, for the palette, the
    /// menu and the hints. With no message for it selected: why it is not set up, if
    /// it is not.
    pub(crate) fn note_caps(&self) -> NoteCaps {
        self.note_caps_for(self.timeline.selected)
    }

    /// Same as [`Self::note_caps`] for a specific message selection (used by the command
    /// palette so it obeys the same selection eligibility as message actions).
    pub(crate) fn note_caps_for(&self, index: Option<usize>) -> NoteCaps {
        let selected = index.and_then(|index| self.messages().get(index));
        let offer = |kind: NoteKind, why: Option<&'static str>| match selected
            .map(|message| self.note_offer(message, kind))
        {
            Some(NoteOffer::NotThis) | None => {
                why.map_or(NoteOffer::NotThis, NoteOffer::Unavailable)
            }
            Some(offer) => offer,
        };
        // A finished note can be made anew where one could be made at all.
        let again = |kind: NoteKind, why: Option<&'static str>| {
            let finished = selected.filter(|message| {
                matches!(
                    self.note_offer(message, kind),
                    NoteOffer::Hide | NoteOffer::Show
                )
            });
            match finished.map(|message| self.note_run(message, kind)) {
                Some(NoteOffer::Run) => NoteOffer::Run,
                _ => why.map_or(NoteOffer::NotThis, NoteOffer::Unavailable),
            }
        };
        let transcriber = self.notes.transcriber.as_ref();
        let no_transcriber = transcriber.err().map(|why| why.message());
        let translator = self.notes.translator.as_ref();
        let no_translator = translator.err().map(|why| why.message());
        NoteCaps {
            transcribe: offer(NoteKind::Transcript, no_transcriber),
            translate: offer(NoteKind::Translation, no_translator),
            transcribe_again: again(NoteKind::Transcript, no_transcriber),
            translate_again: again(NoteKind::Translation, no_translator),
        }
    }
}

#[cfg(test)]
mod tests;
