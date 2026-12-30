//! What is lost if the app is closed or the browser's page loaded again now: files that wait, sends that
//! are not answered, and whatever else only this session has.

use crate::app::{App, ComposeMode};

/// What loading the browser's page again now would lose ([`App::reload_loses`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReloadLoses {
    /// Files or a recording: waiting in a composer, being read or recorded, or on their way.
    pub files: bool,
    /// A recovery key that is shown, waits to be, or is being made.
    pub recovery_key: bool,
    /// A message handed to the worker and not answered yet.
    pub message: bool,
    /// A message begun to somebody there is no chat with yet, which is stored nowhere: the
    /// stopped page offers it ([`App::composer_text`]).
    pub begun_chat: bool,
    /// Such a message that waits for its account to log in again. It is offered to nobody.
    pub kept_chat: bool,
    /// A room archive being made.
    pub archive: bool,
    /// The text of a message being edited, which is stored nowhere either. The browser does
    /// not ask about it ([`Self::anything`]); a page that stopped names it.
    pub edit: bool,
}

impl ReloadLoses {
    /// Whether the browser asks before the page goes.
    pub fn anything(self) -> bool {
        let asked_about = Self {
            edit: false,
            ..self
        };
        asked_about != Self::default()
    }
}

impl App {
    /// Updates how many picked, pasted, or dropped files the shell is currently reading.
    pub fn set_reading_files(&mut self, count: usize) {
        if self.attach.reading_files != count {
            if count > self.attach.reading_files {
                self.attach.leaving_anyway = false;
            }
            self.attach.reading_files = count;
            self.dirty = true;
        }
    }

    /// How many picked, pasted, or dropped files the shell is currently reading.
    pub(crate) fn reading_files(&self) -> usize {
        self.attach.reading_files
    }

    /// A send was handed to the worker and not answered yet: at the end, the shell
    /// gives the worker longer to finish.
    pub fn sends_out(&self) -> bool {
        self.attach.sends_out()
            || self.big_uploads.running()
            || self.drafts.texts_out()
            || self.edits.any_out()
    }

    /// What loading the browser's page again now would lose: files that wait to be sent or
    /// are on their way, a voice message recorded here, a message on its way, one begun to
    /// somebody there is no chat with yet, a recovery key, or a room archive being made. The
    /// one place that knows: the browser asks before the page goes (`beforeunload`), an update
    /// that would load it again waits (`service_worker::sending`), also one that another tab
    /// started, and a page that was refused a write while it was frozen does not load again by
    /// itself but says what is to be done again (`page::reload_to_continue`).
    pub fn reload_loses(&self) -> ReloadLoses {
        let begun_chat = self.message_at_stake();
        ReloadLoses {
            files: self.attach.sends_out()
                || self.big_uploads.running()
                || self.voice_at_stake()
                || self.files_at_stake(),
            recovery_key: self.recovery_at_stake(),
            message: self.drafts.texts_out() || self.edits.any(),
            begun_chat: begun_chat && self.message_written(),
            kept_chat: begun_chat && !self.message_written(),
            archive: self.archive_runs(),
            edit: matches!(self.compose_mode, ComposeMode::Edit(_))
                && !self.composer.text().trim().is_empty(),
        }
    }

    /// Whether that is anything at all.
    pub fn reload_held(&self) -> bool {
        self.reload_loses().anything()
    }

    /// Whether files wait that only the user can give the browser's page again.
    fn files_at_stake(&self) -> bool {
        self.attach.waiting() > 0 && !self.attach.leaving_anyway
    }

    /// Whether loading the browser's page again waits, and why, in a toast: files that wait
    /// to be sent would be lost. It holds once: a second try within
    /// [`crate::recovery::LEAVE_AGAIN`] goes ahead, as with a voice message
    /// ([`Self::voice_holds_leaving`]).
    pub(in crate::app) fn files_hold_reload(&mut self) -> bool {
        let asked = self.attach.reload_asked.take();
        if !self.files_at_stake() {
            return false;
        }
        let now = crate::time::Instant::now();
        if asked.is_some_and(|at| now.saturating_duration_since(at) < crate::recovery::LEAVE_AGAIN)
        {
            self.attach.leaving_anyway = true;
            return false;
        }
        self.attach.reload_asked = Some(now);
        self.show_toast(match self.attach.waiting() {
            1 => "A file is not sent yet. Reload again to leave anyway: you would have to add \
                  it again."
                .to_owned(),
            n => format!(
                "{n} files are not sent yet. Reload again to leave anyway: you would have to \
                 add them again."
            ),
        });
        true
    }

    /// A message was handed to the worker and not answered yet: its draft is cleared
    /// only once the answer says the send queue holds it, so the shell waits a moment
    /// for that answer before it stops the worker.
    pub fn texts_out(&self) -> bool {
        self.drafts.texts_out()
    }
}
