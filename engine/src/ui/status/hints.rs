//! What the keys do where the focus is, for the free end of the terminal's status line. The
//! browser's line has no hints.

use crate::action::{Action, Dir, Pane};
use crate::app::App;
use crate::keymap::Context;
use crate::model::{FailedChange, Message};
use crate::notes::NoteKind;

/// A key and what it does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Hint {
    pub(super) key: String,
    pub(super) text: &'static str,
    /// What a click on it does, where it stands for one thing.
    pub(super) action: Option<Action>,
}

/// The hints for the pane with the focus, the most useful first: what does not fit is left out
/// from the end.
pub(super) fn hints(app: &App) -> Vec<Hint> {
    let mut hints = Hints {
        app,
        context: match app.focus {
            Pane::Composer => Context::Composer,
            Pane::Timeline => Context::Timeline,
            Pane::Sidebar => Context::Sidebar,
        },
        list: Vec::new(),
    };
    if app.focus == Pane::Composer && app.thread_open() {
        // Closing a thread returns to the room.
        let key = hints
            .key(Action::CloseThread)
            .or_else(|| hints.key(Action::Back))
            .or_else(|| app.keymap.label_for(Action::CloseThread).map(str::to_owned));
        hints.push(key, "back to room", Some(Action::CloseThread));
    }
    if crate::ui::one_pane(app, app.screen.width) && app.focus != Pane::Sidebar {
        // The room list is hidden at this width; this is the mouse's way to it.
        let list = Some(Action::Focus(Pane::Sidebar));
        hints.push(Some("☰".to_owned()), "rooms", list);
    }
    match app.focus {
        Pane::Composer => composer(&mut hints),
        Pane::Timeline => timeline(&mut hints),
        Pane::Sidebar => sidebar(&mut hints),
    }
    hints.list
}

struct Hints<'a> {
    app: &'a App,
    context: Context,
    list: Vec<Hint>,
}

impl Hints<'_> {
    fn key(&self, action: Action) -> Option<String> {
        let keymap = &self.app.keymap;
        keymap
            .label_in(self.context, action)
            .or_else(|| keymap.label_in(Context::Global, action))
            .map(str::to_owned)
    }

    /// Nothing without a key.
    fn push(&mut self, key: Option<String>, text: &'static str, action: Option<Action>) {
        self.list.extend(key.map(|key| Hint { key, text, action }));
    }

    /// What `action` does here, if it is available and has a key.
    fn add(&mut self, action: Action, text: &'static str) {
        let app = self.app;
        if action.available_with_voice(app.platform, app.browser_voice_enabled()) {
            self.push(self.key(action), text, Some(action));
        }
    }

    /// Two keys that belong together, as up and down; one of them where the other has none.
    fn add_pair(&mut self, (one, other): (Action, Action), text: &'static str) {
        let keys = match (self.key(one), self.key(other)) {
            (Some(one), Some(other)) => Some(format!("{one}{other}")),
            (one, other) => one.or(other),
        };
        self.push(keys, text, None);
    }
}

fn composer(hints: &mut Hints) {
    let app = hints.app;
    if app.playing_voice_note_here() {
        hints.add(Action::PlayVoiceNote, "stop voice");
    } else if app.can_play_voice_note() && app.recording().is_none() {
        hints.add(Action::PlayVoiceNote, "listen");
    }
    hints.add(Action::Send, "send");
    hints.add(Action::Newline, "line break");
    hints.add(Action::SelectOlder, "select message");
    // Has no key unless the user gave it one.
    hints.add(Action::EditLast, "edit last message");
    hints.add(Action::Attach, "attach file");
    // Only where the machine has something to record with — or while one runs, when the key
    // stops it.
    if app.recording().is_some() {
        hints.add(Action::RecordVoice, "stop recording");
    } else if app.recording_refused().is_none() {
        hints.add(Action::RecordVoice, "record voice");
    }
}

fn timeline(hints: &mut Hints) {
    let app = hints.app;
    if app.selected_big_upload_running() {
        // A big file of ours on its way: Del stops it, nothing is sent.
        hints.add(Action::Delete, "cancel upload");
    } else if app.selected_failed() {
        // A send whose file was lost is not tried again: it can only be discarded.
        if !app.selected_lost() {
            hints.add(Action::Reply, "try again");
        }
        // What Del throws away of a message on the server: the change that did not go out.
        let discard = match app.selected_failed_change() {
            Some(FailedChange::Edit) => "discard edit",
            Some(FailedChange::Deletion) => "keep message",
            Some(FailedChange::Reaction) => "remove reaction",
            Some(FailedChange::Several) | None => "discard",
        };
        hints.add(Action::Delete, discard);
    } else {
        message(hints);
    }
    hints.add(Action::Back, "back");
}

/// What can be done with the selected message.
fn message(hints: &mut Hints) {
    let app = hints.app;
    // Voice and audio played in here: `x`, and with mpv `Space` and the arrows on the message
    // that plays.
    let audio = app.audio_caps();
    if audio.selected {
        hints.add(Action::PlayAudio, "stop");
        if audio.can_pause {
            let pause = if audio.paused { "resume" } else { "pause" };
            hints.add(Action::PauseAudio, pause);
            let seek = (Action::SeekAudio(Dir::Left), Action::SeekAudio(Dir::Right));
            hints.add_pair(seek, "seek");
        }
        if audio.speed_refused.is_none() {
            hints.add(Action::PlaybackSpeed, "speed");
        }
    } else if audio.can_play {
        hints.add(Action::PlayAudio, "play");
    }
    // Text under the message, where a program for it is set up.
    let notes = app.note_caps();
    for (offer, kind, action) in [
        (notes.transcribe, NoteKind::Transcript, Action::Transcribe),
        (notes.translate, NoteKind::Translation, Action::Translate),
    ] {
        if offer.possible() {
            hints.add(action, offer.word(kind));
        }
    }
    let in_app = audio.selected || audio.can_play;
    // What opening the selected message does, if anything.
    let open = app
        .timeline
        .selected
        .and_then(|i| app.room()?.messages.get(i))
        .and_then(|message| timeline_open_hint(app, message, in_app));
    if let Some(open) = open {
        hints.add(Action::Open, open);
    }
    hints.add(Action::Reply, "reply");
    // Inside a thread: no thread of a thread.
    if !app.thread_open() {
        hints.add(Action::OpenThread, "thread");
    }
    hints.add(Action::Edit, "edit");
    hints.add(Action::React, "react");
    hints.add(Action::Delete, "delete");
    hints.add(Action::Copy, "copy");
    // Only where there is something to save.
    if app.can_save() {
        hints.add(Action::Save, "save");
    }
}

fn sidebar(hints: &mut Hints) {
    hints.add_pair((Action::SidebarUp, Action::SidebarDown), "move");
    hints.add(Action::SidebarOpen, "open");
    hints.push(Some("type".to_owned()), "to filter", None);
}

/// Short verb for `Action::Open` on a selected timeline message (`"vote"`, `"play"`, or
/// `"view"`). Used directly by the terminal status bar; the browser status bar
/// (`draw_browser`) omits per-message hints, while keeping the same non-fallthrough rule
/// so a video with a thumbnail never turns into `"view"`.
pub(crate) fn timeline_open_hint(
    app: &App,
    message: &Message,
    in_app_audio: bool,
) -> Option<&'static str> {
    if message.poll.as_ref().is_some_and(|poll| !poll.ended) {
        Some("vote")
    } else if message.is_playable() && !(in_app_audio && message.is_sound()) {
        (!app.platform.is_browser() || (message.is_video() && app.video_offered()))
            .then_some("play")
    } else if let Some(image) = &message.image {
        Some(if app.images.plays_on_click(image) {
            "play"
        } else {
            "view"
        })
    } else {
        None
    }
}

#[cfg(test)]
mod tests;
